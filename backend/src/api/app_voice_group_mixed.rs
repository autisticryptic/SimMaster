//! Single admin-session mixed CREATE route; no owner override or replay DTO.
use super::*;
use axum::{extract::FromRequestParts, http::{request::Parts,Uri}, routing::MethodRouter};
use crate::{api::auth::AdminSessionCheck,connectivity::app_voice::providers::jegotrip::{
    group_create::{self,MixedGroupInput},group_directory_data::Relation,
    group_management::{property,PublicProperty},group_relation_updates::native_type_from_mtc,
    rpc_stream::{RpcProperty,MAX_FIELD_BYTES,MAX_MAP_ENTRIES},
}};
use serde::de::{value::MapAccessDeserializer,MapAccess,Visitor};
use super::group_management::GroupPropertyRequest;

const INVALID:&str="app_account_group_mixed_invalid";
const AUTH:&str="app_account_group_mixed_auth_required";
const MAX_MIXED_REQUEST_BYTES:usize=128*1024;

pub(super) fn route()->MethodRouter<AppState>{post(create).layer(DefaultBodyLimit::max(MAX_MIXED_REQUEST_BYTES))}

struct WebSession(Arc<AdminSessionCheck>);
impl FromRequestParts<AppState> for WebSession {
    type Rejection=Response;
    async fn from_request_parts(parts:&mut Parts,state:&AppState)->Result<Self,Self::Rejection>{
        AdminSessionCheck::capture(&state.database,&parts.headers).map(|check|Self(Arc::new(check))).ok_or_else(||failure(AUTH))
    }
}

// Reject positional arrays at every struct node, without rounding, coercion,
// or losing Serde's duplicate and unknown-field checks.
struct Object<T>(T);
impl<'de,T:Deserialize<'de>> Deserialize<'de> for Object<T>{
    fn deserialize<D:serde::Deserializer<'de>>(de:D)->Result<Self,D::Error>{
        struct MapOnly<T>(std::marker::PhantomData<T>);
        impl<'de,T:Deserialize<'de>> Visitor<'de> for MapOnly<T>{
            type Value=Object<T>;
            fn expecting(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("a request object")}
            fn visit_map<A:MapAccess<'de>>(self,map:A)->Result<Self::Value,A::Error>{T::deserialize(MapAccessDeserializer::new(map)).map(Object)}
        }
        de.deserialize_map(MapOnly(std::marker::PhantomData))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MixedMember{
    label:String, relation_type:u32, first:String, second:String,
    #[serde(default)] properties:Vec<Object<ImSendDataField>>,
}
impl Drop for MixedMember{fn drop(&mut self){for s in [&mut self.label,&mut self.first,&mut self.second]{zeroize::Zeroize::zeroize(s);}}}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MixedFields{
    expected_revision:u64,nonce:String,name:String,group_type:u32,members:Vec<Object<MixedMember>>,
    #[serde(default)] properties:Vec<Object<GroupPropertyRequest>>,
    consent:bool,resolution_read_consent:bool,write_consent:bool,properties_read_consent:bool,
}
impl Drop for MixedFields{fn drop(&mut self){zeroize::Zeroize::zeroize(&mut self.nonce);zeroize::Zeroize::zeroize(&mut self.name);}}
impl MixedFields{
    fn measure(&self)->Result<usize,&'static str>{
        let text=|v:&str|!v.as_bytes().contains(&0)&&v.len()<=MAX_FIELD_BYTES;
        if self.expected_revision==0||self.nonce.len()!=32||!self.nonce.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))
            ||self.group_type>4||self.name.is_empty()||!text(&self.name)||self.members.is_empty()
            ||self.members.len()>MAX_MAP_ENTRIES||self.properties.len()>MAX_MAP_ENTRIES-2{return Err(INVALID);}
        let mut wire=128usize+self.name.len();
        let mut metadata=self.members.len()*std::mem::size_of::<Relation<'_>>()+self.properties.len()*std::mem::size_of::<PublicProperty<'_>>();
        let mut has_aid=false;
        for(i,Object(member))in self.members.iter().enumerate(){
            has_aid|=!group_create::mixed_label_is_uid(member.label.as_bytes()).map_err(|_|INVALID)?;
            if self.members[..i].iter().any(|m|m.0.label==member.label)||!text(&member.first)||!text(&member.second)
                ||member.properties.len()>MAX_MAP_ENTRIES||!native_type_from_mtc(member.relation_type).is_ok_and(|flags|group_create::valid_member_type(member.label.as_bytes(),b"",flags)){return Err(INVALID);}
            wire=wire.checked_add(20+member.label.len()+member.first.len()+member.second.len()).ok_or(INVALID)?;
            metadata=metadata.checked_add(member.properties.len()*std::mem::size_of::<RpcProperty<'_>>()).ok_or(INVALID)?;
            for(j,Object(p))in member.properties.iter().enumerate(){
                if p.key.len()>MAX_FIELD_BYTES||p.value.len()>MAX_FIELD_BYTES||p.key.contains(&0)||p.value.contains(&0)||member.properties[..j].iter().any(|old|old.0.key==p.key){return Err(INVALID);}
                wire=wire.checked_add(8+p.key.len()+p.value.len()).ok_or(INVALID)?;
            }
        }
        for(i,Object(p))in self.properties.iter().enumerate(){
            let field=property(&p.borrowed()).map_err(|_|INVALID)?;
            if field.key==b"Group.Org.Name"||field.key==b"Group.Org.Type"{return Err(INVALID);}
            for old in &self.properties[..i]{if property(&old.0.borrowed()).map_err(|_|INVALID)?.key==field.key{return Err(INVALID);}}
            wire=wire.checked_add(8+field.key.len()+field.value.len()).ok_or(INVALID)?;
        }
        if !has_aid||wire>MAX_FIELD_BYTES{return Err(INVALID);}Ok(metadata)
    }
}

fn public_error(code:&'static str)->&'static str{
    match code{
        INVALID|AUTH|"app_account_line_invalid"|"app_account_revision_invalid"|"app_account_revision_conflict"|"app_account_not_found"
        |"app_account_group_mixed_consent_required"|"app_account_group_mixed_write_consent_required"|"app_account_group_mixed_timeout"
        |"app_account_group_mixed_not_installed"|"app_account_group_mixed_write_not_installed"|"app_account_group_create_not_installed"
        |"app_account_relation_uncertain"|"app_account_relation_nonce_conflict"|"app_account_relation_preparing"|"app_account_relation_nonce_retired"|"app_account_relation_legacy_intent"
        |"app_account_relation_capacity"|"app_account_relation_full"|"app_account_relation_storage_failed"|"database_unavailable"=>code,
        "app_account_multi_aid_realm_mismatch"|"app_account_multi_aid_input_invalid"=>INVALID,
        "app_account_multi_aid_timeout"|"app_account_session_alias_timeout"=>"app_account_group_mixed_timeout",
        "app_account_multi_aid_capacity"|"app_account_session_alias_capacity"=>"app_account_relation_capacity",
        _=>"app_account_group_mixed_scope_invalid",
    }
}

async fn create(WebSession(admin):WebSession,State(manager):State<Arc<AccountManager>>,Path(line):Path<String>,uri:Uri,
    input:Result<Json<Object<MixedFields>>,JsonRejection>)->Response{
    if uri.query().is_some(){return failure(INVALID);}
    let request=match input{
        Ok(Json(Object(fields)))=>fields,
        Err(e) if e.status()==StatusCode::PAYLOAD_TOO_LARGE=>return failure("app_account_group_mixed_request_too_large"),
        Err(_)=>return failure(INVALID),
    };
    if !request.consent||!request.resolution_read_consent{return failure("app_account_group_mixed_consent_required");}
    if !request.write_consent{return failure("app_account_group_mixed_write_consent_required");}
    let metadata=match request.measure(){Ok(n)=>n,Err(e)=>return failure(e)};
    let scratch=match manager.reserve_admin_mixed_scratch(&line,request.expected_revision,metadata,&admin){Ok(s)=>s,Err(e)=>return failure(public_error(e))};
    let prepared={
        let members=request.members.iter().map(|Object(m)|Relation{label:m.label.as_bytes(),flags:native_type_from_mtc(m.relation_type).expect("measured MTC enum"),
            first:m.first.as_bytes(),second:m.second.as_bytes(),properties:m.properties.iter().map(|Object(p)|RpcProperty{key:&p.key,value:&p.value}).collect()}).collect::<Vec<_>>();
        let props=request.properties.iter().map(|Object(p)|p.borrowed()).collect::<Vec<_>>();
        let draft=MixedGroupInput{name:&request.name,kind:request.group_type,members:&members,properties:&props,nonce:&request.nonce,read_properties:request.properties_read_consent};
        manager.prepare_admin_mixed_group(&line,request.expected_revision,draft,request.consent,request.resolution_read_consent,request.write_consent,admin,&scratch)
    };
    drop(request);drop(scratch);
    match prepared{
        Ok(p)=>success(StatusCode::OK,Box::pin(manager.finish_admin_mixed_group(p)).await.map_err(public_error)),
        Err(e)=>failure(public_error(e)),
    }
}
