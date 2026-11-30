//! Internal member DATA for a single mixed-group draft. This never returns a
//! CREATE body, an owner role assertion, or permission to send a request.
use super::*;
use super::super::{
    arc_session::RelationIdentity, group_owner_only::OwnerOnlySource,
    ue_alias_action::{AliasAction,AliasObservation}, ue_batch_read::BatchMemberRows,
    ue_realm::RealmContext, user_entry_data::{Aid,AidKind,RecipientUri},
};
use std::mem::size_of;

pub(in super::super) struct MaterializedMembers {
    draft: Arc<CreateInput>, rows: Zeroizing<Vec<u8>>, inserted_owner: bool,
    _charge: Arc<NativeRpcReservation>,
}
impl MaterializedMembers {
    // Only the independently approved original draft has a wire builder.
    pub(in super::super) fn canonical_for_mixed_write(&self,approval:&super::super::account_runtime::MixedWriteApproval,scope:&RpcConnectionScope)->Result<MixedCreateWire,CodecError>{
        if !approval.matches(&self.draft,scope)||!self._charge.belongs_to(scope)||self.rows.first()!=Some(&0)||self.draft.properties.first()!=Some(&0){return Err(CodecError::InvalidField);}
        let size=3+self.rows.len()+self.draft.properties.len();
        if size>MAX_FIELD_BYTES{return Err(CodecError::TooLarge);}
        let charge=scope.reserve_native_rpc(size+size_of::<super::super::account_runtime::MixedGroupWrite>()+256)?;
        let mut bytes=Zeroizing::new(Vec::with_capacity(size));
        bytes.extend_from_slice(&[0,0,1,0,0]);bytes.extend_from_slice(&self.rows[1..]);bytes.extend_from_slice(&self.draft.properties[1..]);
        Ok(MixedCreateWire{bytes,charge})
    }
    pub(in super::super) fn matches_draft(&self, draft:&Arc<CreateInput>,scope:&RpcConnectionScope)->bool{
        Arc::ptr_eq(&self.draft,draft)&&draft.preparation_only()&&draft.belongs_to(scope)&&self._charge.belongs_to(scope)
    }
    #[cfg(test)] pub(in super::super) fn fixture_inserted_owner(&self)->bool{self.inserted_owner}
    #[cfg(test)] pub(in super::super) fn fixture_member(&self,label:&[u8])->Option<Relation<'_>>{
        read_rows(&self.rows,0).ok()?.into_iter().find(|r|r.label==label)
    }
}

pub(in super::super) struct MixedCreateWire{bytes:Zeroizing<Vec<u8>>,charge:Arc<NativeRpcReservation>}
impl MixedCreateWire{
    pub(in super::super) fn bytes(&self)->&[u8]{&self.bytes}
    pub(in super::super) fn belongs_to(&self,scope:&RpcConnectionScope)->bool{self.charge.belongs_to(scope)}
}

/// Validate the frozen record boundaries before allocating borrowed model
/// vectors. Budget both the one added owner and the transient insertion copy.
fn measure_rows(bytes:&[u8])->Result<(usize,usize),CodecError>{
    let mut r=Reader::new(bytes)?;
    let count=r.count(20)?;
    let(mut total,mut largest)=(0usize,0usize);
    for _ in 0..count{
        r.bytes()?;r.u32()?;r.bytes()?;r.bytes()?;
        let fields=r.count(8)?;
        total=total.checked_add(fields).ok_or(CodecError::TooLarge)?;
        largest=largest.max(fields);
        for _ in 0..fields{r.bytes()?;r.bytes()?;}
    }
    r.finish()?;
    let scratch=(count+2)*size_of::<Relation<'_>>()
        +count*(size_of::<Aid<'_>>()+size_of::<(&[u8],&[u8])>())
        +total*size_of::<RpcProperty<'_>>()+2*largest*size_of::<&RpcProperty<'_>>()+256;
    Ok((count,scratch))
}

fn read_rows(bytes:&[u8],extra:usize)->Result<Vec<Relation<'_>>,CodecError>{
    let mut r=Reader::new(bytes)?;
    let count=r.count(20)?;
    let mut rows=Vec::with_capacity(count+extra);
    for _ in 0..count{
        let label=r.bytes()?;
        if rows.last().is_some_and(|x:&Relation<'_>|!compare_keys(x.label,label).is_lt()){return Err(CodecError::InvalidField);}
        rows.push(Relation{label,flags:r.u32()?,first:r.bytes()?,second:r.bytes()?,properties:r.properties()?});
    }
    r.finish()?;
    Ok(rows)
}

fn rename_one<'a>(rows:&mut Vec<Relation<'a>>,source:&[u8],destination:&'a [u8])->Result<(),CodecError>{
    let index=rows.iter().position(|row|row.label==source).ok_or(CodecError::InvalidField)?;
    if source==destination{return Ok(());}
    // 55DFEC: insert_unique first, erase the old key even on collision. The
    // destination's entire existing record is retained; never combine roles.
    if !rows.iter().any(|row|row.label==destination){
        let record=&mut rows[index];
        let copy=Relation{label:destination,flags:record.flags,first:record.first,second:record.second,
            properties:std::mem::take(&mut record.properties)};
        rows.push(copy);
    }
    rows.remove(index);
    Ok(())
}

impl CreateInput{
    pub(in super::super) fn materialize_read_draft<'a>(self:&'a Arc<Self>,action:&Arc<AliasAction>,aliases:&AliasObservation,
        batch:&BatchMemberRows<'a>,realm:&Arc<RealmContext>,identity:&'a RelationIdentity,source:&'a OwnerOnlySource)
        ->Result<MaterializedMembers,CodecError>{
        let owner=action.owner();let scope=action.scope();
        if !self.preparation_only()||!self.belongs_to(&scope)||!action.realm_is(realm)||!batch.matches_alias(action){return Err(CodecError::InvalidField);}
        let uid=identity.uid_for(owner,&scope).filter(|v|valid_uid(v)).ok_or(CodecError::InvalidField)?;
        let first=source.first_for_mixed(owner,&scope,identity).ok_or(CodecError::InvalidField)?;
        let (count,scratch)=measure_rows(&self.members)?;
        if count!=self.initial_members||batch.len()==0||batch.len()>count{return Err(CodecError::InvalidField);}
        let _scratch=scope.reserve_native_rpc(scratch)?;
        let mut rows=read_rows(&self.members,2)?;
        let mut alias_pairs=Vec::with_capacity(count);
        let mut remote_count=0;
        for row in &rows{
            let uri=RecipientUri::parse(row.label)?;
            if let Some(authority)=uri.authority(){
                if !realm.same_value(authority){return Err(CodecError::InvalidField);}
                alias_pairs.push(uri.aid());
            }
            if uri.kind()!=AidKind::Uid{remote_count+=1;}
        }
        if remote_count!=batch.len(){return Err(CodecError::InvalidField);}
        // GroupMgr +8 and the UE UID have the same authenticated source in
        // this supported login. A wrapped UID is NOT an exact UID match. A
        // reported (kind,value) match suppresses insertion, not role validation.
        let raw_uid_present=rows.iter().any(|row|row.label==uid);
        let alias_present=aliases.contains_any_for(action,realm,&alias_pairs).ok_or(CodecError::InvalidField)?;
        let mut changes:Vec<(&[u8],&[u8])>=Vec::with_capacity(batch.len());
        for i in 0..batch.len(){
            let (label,destination)=batch.row(i).ok_or(CodecError::InvalidField)?;
            if RecipientUri::parse(label)?.kind()==AidKind::Uid||!valid_uid(destination)
                ||!rows.iter().any(|row|row.label==label)||changes.iter().any(|(s,d)|*s==label||*d==destination){
                return Err(CodecError::InvalidField);
            }
            changes.push((label,destination));
        }
        // UID-kind local labels pass through byte-for-byte. Remote sources
        // and destinations are disjoint, and destinations are unique, so DATA
        // ordering of these supported pairs cannot change the collision result.
        changes.sort_unstable_by(|a,b|compare_keys(a.1,b.1));
        let inserted_owner=!raw_uid_present&&!alias_present;
        if inserted_owner{rows.push(Relation{label:uid,flags:EXPLICIT_OWNER_TYPE,first,second:b"",properties:Vec::new()});}
        for (label,destination) in changes{rename_one(&mut rows,label,destination)?;}
        if rows.is_empty()||rows.len()>MAX_MAP_ENTRIES{return Err(CodecError::TooLarge);}
        rows.sort_unstable_by(|a,b|compare_keys(a.label,b.label));
        let mut size=5usize;
        for row in &rows{
            size=size.checked_add(20+row.label.len()+row.first.len()+row.second.len()).ok_or(CodecError::TooLarge)?;
            for p in &row.properties{size=size.checked_add(8+p.key.len()+p.value.len()).ok_or(CodecError::TooLarge)?;}
        }
        if size.checked_add(self.properties.len()+3).is_none_or(|n|n>MAX_FIELD_BYTES){return Err(CodecError::TooLarge);}
        let charge=scope.reserve_native_rpc(size*2+size_of::<MaterializedMembers>()+256)?;
        let mut w=Writer::measured(size)?;w.u32(rows.len()as u32)?;
        for row in rows{w.bytes(row.label)?;w.u32(row.flags)?;w.bytes(row.first)?;w.bytes(row.second)?;w.properties(&row.properties)?;}
        let normalized=Zeroizing::new(w.finish().expose_to_transport().to_vec());
        if !batch.matches_alias(action)||!aliases.current()||!action.realm_is(realm){return Err(CodecError::InvalidField);}
        Ok(MaterializedMembers{draft:self.clone(),rows:normalized,inserted_owner,_charge:charge})
    }
}
