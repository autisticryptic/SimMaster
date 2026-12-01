//! Frozen input for an internal mixed-member CREATE preparation, never wire
//! arguments. In particular, this does not infer a role or a session owner.
use super::*;
use super::super::user_entry_data::{AidKind, RecipientUri};

#[derive(Clone,Copy)]
pub(crate) struct MixedGroupInput<'a>{
    pub name:&'a str,pub kind:u32,pub members:&'a [Relation<'a>],pub properties:&'a [PublicProperty<'a>],
    pub nonce:&'a str,pub read_properties:bool,
}
// Only parses a label; it cannot attest the current realm or grant any read.
pub(crate) fn mixed_label_is_uid(label:&[u8])->Result<bool,CodecError>{Ok(RecipientUri::parse(label)?.kind()==AidKind::Uid)}
impl CreateInput{
    pub(in super::super) fn capture_preparation(scope:&RpcConnectionScope,input:MixedGroupInput<'_>)->Result<Arc<Self>,CodecError>{
        Self::capture_preparation_mode(scope,input,false)
    }
    pub(in super::super) fn capture_preparation_mode(scope:&RpcConnectionScope,input:MixedGroupInput<'_>,admin_mixed:bool)->Result<Arc<Self>,CodecError>{
        let MixedGroupInput{name,kind,members,properties,read_properties,..}=input;
        let props=properties_size(name,kind,properties)?;
        if members.is_empty()||members.len()>MAX_MAP_ENTRIES{return Err(CodecError::InvalidField);}
        let mut size=5usize;
        let mut unresolved=false;
        for (i,m) in members.iter().enumerate(){
            unresolved|=RecipientUri::parse(m.label)?.kind()!=AidKind::Uid;
            if !valid_member_type(m.label,b"",m.flags)||m.properties.len()>MAX_MAP_ENTRIES{return Err(CodecError::InvalidField);}
            if members[..i].iter().any(|old|old.label==m.label){return Err(CodecError::DuplicateKey);}
            field(m.first)?;field(m.second)?;
            size=size.checked_add(20+m.label.len()+m.first.len()+m.second.len()).ok_or(CodecError::TooLarge)?;
            for (j,p) in m.properties.iter().enumerate(){
                field(p.key)?;field(p.value)?;
                if m.properties[..j].iter().any(|old|old.key==p.key){return Err(CodecError::DuplicateKey);}
                size=size.checked_add(8+p.key.len()+p.value.len()).ok_or(CodecError::TooLarge)?;
            }
        }
        if !unresolved{return Err(CodecError::InvalidField);}
        let total=size.checked_add(props).ok_or(CodecError::TooLarge)?;
        if total.checked_add(3).is_none_or(|n|n>MAX_FIELD_BYTES){return Err(CodecError::TooLarge);}
        let headers=members.len()*std::mem::size_of::<&Relation<'_>>()
            +members.iter().map(|m|m.properties.len()).max().unwrap_or(0)*std::mem::size_of::<&RpcProperty<'_>>()
            +(properties.len()+2)*(std::mem::size_of::<RpcProperty<'_>>()+std::mem::size_of::<&RpcProperty<'_>>());
        let charge=scope.reserve_native_rpc(total*2+std::mem::size_of::<Self>()+headers+512)?;
        let mut ordered:Vec<_>=members.iter().collect();
        ordered.sort_unstable_by(|a,b|compare_keys(a.label,b.label));
        let mut w=Writer::measured(size)?;
        w.u32(ordered.len()as u32)?;
        for m in ordered{w.bytes(m.label)?;w.u32(m.flags)?;w.bytes(m.first)?;w.bytes(m.second)?;w.properties(&m.properties)?;}
        let body=Zeroizing::new(w.finish().expose_to_transport().to_vec());
        let properties=encode_properties(name,kind,properties,props)?;
        let domain:&[u8]=if admin_mixed {b"original-admin-mixed-group-preparation-v1"} else {b"original-mixed-group-read-preparation-v1"};
        let fingerprint=digest(&[domain,&body,&properties,&[u8::from(read_properties)]]);
        Ok(Arc::new(Self{owner_only:None,preparation_only:true,admin_mixed,owner:Zeroizing::new(Vec::new()),members:body,
            property_count:input.properties.len()+2,initial_members:members.len(),read_properties,properties,fingerprint,_budget:charge}))
    }
}
