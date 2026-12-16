//! Independent AccountAlive configuration. Legacy stcp is explicitly NOT TLS.
//! Only a matching original bootstrap reference may select a configured peer.
use super::{object_reference::{parse_object_reference,ReferenceTarget},rpc_stream::MAX_FIELD_BYTES};
use serde::{Deserialize,Serialize};
use std::{fmt,sync::Arc};
use zeroize::Zeroize;
#[derive(Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountAliveConfig{
    pub allow_legacy_stcp:bool,
    #[serde(default="default_interval")]
    pub interval_seconds:u32,
    /// Optional continuous outage limit for an approved agent. No SDK login
    /// is initiated here. The existing per-line supervisor owns recovery.
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub outage_timeout_seconds:Option<u32>,
    pub endpoints:Vec<AccountAliveEndpoint>,
}
fn default_interval()->u32{180}
#[derive(Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountAliveEndpoint{pub host:String,pub port:u16}
impl fmt::Debug for AccountAliveConfig{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("AccountAliveConfig(<redacted>)")}}
impl fmt::Debug for AccountAliveEndpoint{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("AccountAliveEndpoint(<redacted>)")}}
impl Drop for AccountAliveEndpoint{fn drop(&mut self){self.host.zeroize();}}
#[derive(Clone)]
pub(super) struct AlivePolicy{pub allow_legacy_stcp:bool,pub interval:u32,endpoints:Arc<Vec<AccountAliveEndpoint>>}
impl fmt::Debug for AlivePolicy{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("AlivePolicy(<redacted>)")}}

/// A nonempty, duplicate-free snapshot of exact approved peers in the
/// original reference order. The policy owns the actual addresses.
pub(super) struct AliveRoutes{
    approved:Arc<Vec<AccountAliveEndpoint>>,
    order:Vec<usize>,
    cursor:usize,
}
impl AliveRoutes{
    pub(super) fn current(&self)->&AccountAliveEndpoint{&self.approved[self.order[self.cursor]]}
    pub(super) fn has_alternates(&self)->bool{self.order.len()>1}
    pub(super) fn advance(&mut self){self.cursor=(self.cursor+1)%self.order.len();}
}
impl AlivePolicy{
    pub(super) fn capture(config:&AccountAliveConfig)->Result<Self,&'static str>{
        if config.outage_timeout_seconds.is_some_and(|s| !(15..=1800).contains(&s)
            || !config.allow_legacy_stcp || config.interval_seconds == 0) {
            return Err("app_account_alive_configuration_invalid");
        }
        if config.interval_seconds!=0&&!(60..=600).contains(&config.interval_seconds){return Err("app_account_alive_configuration_invalid");}
        if config.endpoints.len()>16||config.interval_seconds!=0&&config.endpoints.is_empty(){return Err("app_account_alive_configuration_invalid");}
        for (index,endpoint) in config.endpoints.iter().enumerate(){
            if endpoint.port==0||!super::tls_engine::valid_authority(&endpoint.host)||endpoint.host.len()>253
                ||config.endpoints[..index].iter().any(|old|old.host==endpoint.host&&old.port==endpoint.port){return Err("app_account_alive_configuration_invalid");}
        }
        Ok(Self{allow_legacy_stcp:config.allow_legacy_stcp,interval:config.interval_seconds,endpoints:Arc::new(config.endpoints.clone())})
    }
    pub(super) fn bytes(&self)->usize{self.endpoints.iter().map(|e|e.host.len()+2).sum()}
    pub(super) fn select(&self,reference:&[u8])->Result<AliveRoutes,&'static str>{
        if !self.allow_legacy_stcp{return Err("app_account_alive_transport_not_approved");}
        let invalid="app_account_alive_reference_invalid";
        if reference.len()>MAX_FIELD_BYTES{return Err(invalid);}
        let reference=parse_object_reference(reference).map_err(|_|invalid)?;
        if reference.identity()!=b"AccountAlive"||reference.components().len()!=1{return Err(invalid);}
        let ReferenceTarget::Direct(endpoints)=reference.target()else{return Err(invalid);};
        // Admit the entire reference before dialing any peer, never just its
        // approved prefix, and never infer peers from the allowlist alone.
        if endpoints.is_empty()||endpoints.len()>self.endpoints.len(){return Err(invalid);}
        let mut order=Vec::with_capacity(endpoints.len());
        for endpoint in endpoints{
            if endpoint.scheme()!=b"stcp"||endpoint.router_id().is_some(){return Err(invalid);}
            let index=self.endpoints.iter().position(|e|e.host.as_bytes()==endpoint.host()&&e.port==endpoint.port())
                .ok_or("app_account_alive_endpoint_unapproved")?;
            if order.contains(&index){return Err(invalid);}
            order.push(index);
        }
        Ok(AliveRoutes{approved:self.endpoints.clone(),order,cursor:0})
    }
}
