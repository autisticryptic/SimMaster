//! Production raw TCP selection for the explicit native endpoint-TLS Router path.
//! A socket is not TLS/Router/SDK readiness. Every endpoint/ri/trust binding is
//! validated before DNS, and the selected immutable policy stays owner/scoped.
use super::{object_reference::parse_object_reference, rpc_pending::RpcConnectionScope,
    runtime_connector::{BoxRuntimeIo, ConnectError, RuntimeIo, same_authority, validate_tls_anchor},
    session::AttemptOwner, tls_engine::TlsParameters};
use crate::platform::dns::prepare_socket_addrs;
use std::{fmt, future::{Future, poll_fn}, net::SocketAddr, sync::Arc, task::Poll, time::Duration};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

pub struct RouterAnchor<'a> { pub router_id: i32, pub host: &'a str, pub port: u16,
    pub authority: &'a str, pub root: &'a str, pub enable_sni: bool, pub tls_server_name: Option<&'a str> }
impl fmt::Debug for RouterAnchor<'_> { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("RouterAnchor(<redacted>)")} }
struct Target { router_id:i32, host:Zeroizing<String>, port:u16,
    authority:Zeroizing<String>, root:Zeroizing<String>, enable_sni:bool, identity:Arc<()> }
impl Target { fn same_origin(&self,a:&RouterAnchor<'_>)->bool {
    self.router_id==a.router_id && self.host.as_str()==a.host && self.port==a.port
} }
pub struct RouterPolicy { reference:Zeroizing<String>, targets:Vec<Target>, identity:Arc<()>,
    server_hello: bool,
    #[cfg(test)]test_connect_gate:Option<Arc<super::router_connect_detail_test_gate::RouterConnectTestGate>>,
}
pub(super) struct RouterPolicyIdentity(Arc<()>);
impl RouterPolicyIdentity{pub fn matches(&self,policy:&RouterPolicy)->bool{Arc::ptr_eq(&self.0,&policy.identity)}}
impl fmt::Debug for RouterPolicyIdentity{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RouterPolicyIdentity(<redacted>)")}}
impl fmt::Debug for RouterPolicy {fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("RouterPolicy(<redacted>)")} }
impl RouterPolicy {
    /// All anchors are installation data, NOT inferred from decoded DomainName,
    /// an IP resolution or a provider response. No endpoint is silently dropped.
    pub(super) fn supplied(reference:&str, anchors:&[RouterAnchor<'_>])->Result<Self,ConnectError> {
        if reference.is_empty() || reference.len()>65536 || reference.chars().any(char::is_control)
            || anchors.is_empty() || anchors.len()>16 {return Err(ConnectError::InvalidConfiguration);}
        let parsed=parse_object_reference(reference.as_bytes()).map_err(|_|ConnectError::UnsupportedProfile)?;
        let groups=parsed.explicit_tls_router_groups().map_err(|_|ConnectError::UnsupportedProfile)?;
        let mut targets=Vec::new(); let mut used=vec![false;anchors.len()];
        for group in groups { for endpoint in group.endpoints() {
            let host=std::str::from_utf8(endpoint.host()).map_err(|_|ConnectError::InvalidConfiguration)?;
            let matching=anchors.iter().enumerate().filter(|(_,a)| a.router_id==group.router_id() && a.host==host && a.port==endpoint.port()).collect::<Vec<_>>();
            if matching.len()!=1 {return Err(ConnectError::InvalidConfiguration);}
            let (index,anchor)=matching[0];used[index]=true;
            validate_tls_anchor(anchor.authority,anchor.root)?;
            if !same_authority(host,anchor.authority) {return Err(ConnectError::UnsupportedProfile);}
            // A service DNS name and a physical dial address can differ. Keep the
            // original address binding above. rustls and exact SAN verification
            // must use the same explicit identity, with no fallback on failure.
            let tls_identity = match anchor.tls_server_name {
                None => anchor.authority,
                Some(name) if anchor.enable_sni && super::tls_engine::valid_authority(name)
                    && tokio_rustls::rustls::pki_types::DnsName::try_from(name).is_ok() => name,
                Some(_) => return Err(ConnectError::InvalidConfiguration),
            };
            if targets.iter().any(|t:&Target|t.same_origin(anchor)) {continue;}
            if targets.len()==16 {return Err(ConnectError::ResourceLimit);}
            targets.push(Target{router_id:anchor.router_id,host:Zeroizing::new(host.to_owned()),port:anchor.port,
                authority:Zeroizing::new(tls_identity.to_owned()),root:Zeroizing::new(anchor.root.to_owned()),
                enable_sni:anchor.enable_sni,identity:Arc::new(())});
        }}
        if targets.is_empty() || used.iter().any(|used|!*used) {return Err(ConnectError::InvalidConfiguration);}
        Ok(Self{reference:Zeroizing::new(reference.to_owned()),targets,identity:Arc::new(()),server_hello:false,
            #[cfg(test)]test_connect_gate:None,
        })
    }
    pub(super) fn with_server_hello(mut self, enabled: bool) -> Result<Self, ConnectError> {
        // Only clientConnect1/2 with an installed Router ID are covered.
        if enabled && self.targets.iter().any(|target| target.router_id <= 0) {
            return Err(ConnectError::UnsupportedProfile);
        }
        self.server_hello = enabled;
        Ok(self)
    }
    pub(super) fn server_hello(&self) -> bool { self.server_hello }
    /// Select framing only for the original, explicitly configured service.
    /// Never use the DNS result, a redirect or a certificate to pick a domain.
    pub(super) fn jegotrip_agent(&self, index: usize) -> bool {
        self.server_hello && self.targets.get(index).is_some_and(|t| {
            t.enable_sni && t.port == 10900 && t.authority.eq_ignore_ascii_case("cloud.juphoon.com")
                && ["awstlsa.jegotrip.com.cn", "awstlsb.jegotrip.com.cn"].iter()
                    .any(|host| t.host.eq_ignore_ascii_case(host))
        })
    }
    /// The peer can name a logical backend already approved for this service.
    /// This does not change the socket, selected physical target or TLS policy.
    pub(super) fn logical_backends(&self, index: usize) -> Vec<i32> {
        if !self.jegotrip_agent(index) { return Vec::new(); }
        let original = &self.targets[index];
        self.targets.iter().enumerate().filter_map(|(i, target)| {
            (self.jegotrip_agent(i) && target.router_id != original.router_id
                && target.router_id <= i32::from(u16::MAX) && target.root == original.root
                && target.authority.eq_ignore_ascii_case(&original.authority)).then_some(target.router_id)
        }).collect()
    }
    #[cfg(test)]pub(crate) fn connect_detail_test_gate(&mut self,step:super::connect_failure_detail::ConnectFailureStep)->Arc<super::router_connect_detail_test_gate::RouterConnectTestGate>{
        assert!(self.test_connect_gate.is_none());
        let gate=super::router_connect_detail_test_gate::RouterConnectTestGate::arm(step);self.test_connect_gate=Some(gate.clone());gate
    }
    pub(super) fn original_identity(&self)->RouterPolicyIdentity{RouterPolicyIdentity(self.identity.clone())}
    pub(super) fn len(&self)->usize {self.targets.len()}
    pub(super) fn retained_bytes(&self)->usize {
        self.reference.len()+self.targets.iter().map(|target|target.host.len()+target.authority.len()+target.root.len()).sum::<usize>()
    }
    pub(super) fn tls_for(&self,index:usize,handshake:Duration,partial:Duration)->Result<TlsParameters<'_>,ConnectError> {
        let target=self.targets.get(index).ok_or(ConnectError::Scope)?;
        Ok(TlsParameters{authority:&target.authority,root_der_base64:&target.root,tls_only:true,
            enable_sni:target.enable_sni,handshake_timeout:handshake,partial_timeout:partial})
    }
    pub(super) fn router_id(&self,index:usize)->Result<i32,ConnectError> {self.targets.get(index).map(|t|t.router_id).ok_or(ConnectError::Scope)}
}

pub struct ConnectedRouterIo { owner:AttemptOwner, scope:RpcConnectionScope,
    policy:Arc<()>, target:Arc<()>, index:usize, io:Option<BoxRuntimeIo> }
impl fmt::Debug for ConnectedRouterIo {fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("ConnectedRouterIo(<redacted>)")} }
impl ConnectedRouterIo {
    pub(super) fn original<I:RuntimeIo+'static>(owner:&AttemptOwner,scope:&RpcConnectionScope,policy:&RouterPolicy,index:usize,io:I)->Result<Self,ConnectError> {
        let target=policy.targets.get(index).ok_or(ConnectError::Scope)?;
        if !scope.is_open() {return Err(ConnectError::Scope);}
        Ok(Self{owner:owner.clone(),scope:scope.clone(),policy:policy.identity.clone(),target:target.identity.clone(),index,io:Some(Box::new(io))})
    }
    pub(super) fn into_original(mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,policy:&RouterPolicy)->Result<(usize,BoxRuntimeIo),ConnectError> {
        if &self.owner!=owner || !self.scope.matches(scope) || !scope.is_open() || !Arc::ptr_eq(&self.policy,&policy.identity)
            || !policy.targets.get(self.index).is_some_and(|t|Arc::ptr_eq(&self.target,&t.identity)) {return Err(ConnectError::Scope);}
        let io=self.io.take().ok_or(ConnectError::Scope)?;Ok((self.index,io))
    }
}
impl Drop for ConnectedRouterIo {fn drop(&mut self) {if self.io.is_some() {self.scope.close();}}}

pub(super) async fn poll_original<F:Future>(scope:&RpcConnectionScope,future:F)->Result<F::Output,ConnectError> {
    tokio::pin!(future);
    poll_fn(|cx|match scope.with_io_gate(||future.as_mut().poll(cx)) {Some(poll)=>poll.map(Ok),None=>Poll::Ready(Err(ConnectError::Scope))}).await
}
pub(super) async fn poll_before<F:Future>(scope:&RpcConnectionScope,future:F,deadline:std::time::Instant)->Result<F::Output,ConnectError> {
    tokio::pin!(future);
    poll_original(scope,poll_fn(|cx| {
        if std::time::Instant::now()>=deadline {Poll::Ready(Err(ConnectError::Timeout))}
        else {future.as_mut().poll(cx).map(Ok)}
    })).await?
}
pub struct RouterTcpConnector {timeout:Duration}
// Reserve a share of the one startup budget for the other approved targets.
// A fast refusal leaves its unused share available to the remaining candidates.
fn share(end: std::time::Instant, remaining: usize) -> std::time::Instant {
    let now = std::time::Instant::now();
    if remaining <= 1 || now >= end { return end; }
    now + end.duration_since(now) / remaining as u32
}
impl fmt::Debug for RouterTcpConnector {fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("RouterTcpConnector(<redacted>)")} }
impl RouterTcpConnector {
    pub(super) fn new(timeout:Duration)->Result<Self,ConnectError> {
        if timeout.is_zero() || timeout>Duration::from_secs(10) {return Err(ConnectError::InvalidConfiguration);}Ok(Self{timeout})
    }
    pub(super) async fn connect(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,policy:&RouterPolicy)->Result<ConnectedRouterIo,ConnectError> {
        if !scope.is_open() {return Err(ConnectError::Scope);}
        let deadline=std::time::Instant::now().checked_add(self.timeout).ok_or(ConnectError::InvalidConfiguration)?;
        let observation=super::connect_failure_detail::ConnectAttempt::original(owner,scope);
        let group=async {
            let mut attempted=Vec::<(i32,SocketAddr)>::new(); let mut resolved=0usize;
            let mut last_timeout = None;
            for (index,target) in policy.targets.iter().enumerate() {
                if !scope.is_open() {return Err(ConnectError::Scope);}
                if std::time::Instant::now() >= deadline {return Err(ConnectError::Timeout);}
                let target_end = share(deadline, policy.len() - index);
                observation.entering(super::connect_failure_detail::ConnectFailureStep::Dns);
                let dns = async {
                    let deadline = target_end;
                    #[cfg(test)]if let Some(gate)=policy.test_connect_gate.as_ref().filter(|_| index == 0){gate.pause(owner,scope,super::connect_failure_detail::ConnectFailureStep::Dns,deadline).await?;}
                    let lookup=prepare_socket_addrs(&target.host,target.port).map_err(|_|ConnectError::Io)?;
                    poll_before(scope,lookup.resolve(),deadline).await?.map_err(|e| match e.kind() {
                        std::io::ErrorKind::TimedOut => ConnectError::Timeout,
                        _ => ConnectError::Io,
                    })
                };
                let addresses = match tokio::time::timeout_at(target_end.into(), dns).await {
                    Ok(Ok(addrs)) => addrs,
                    Err(_) | Ok(Err(ConnectError::Timeout)) => {
                        last_timeout = Some(super::connect_failure_detail::ConnectFailureStep::Dns);
                        continue;
                    }
                    Ok(Err(ConnectError::Io)) => continue,
                    Ok(Err(e)) => return Err(e),
                };
                let count = addresses.len();
                for (pos, address) in addresses.into_iter().enumerate() {
                    resolved+=1;if resolved>64 {return Err(ConnectError::ResourceLimit);}
                    // Do not merge equal OS targets under different original ri.
                    if attempted.contains(&(target.router_id,address)) {continue;}
                    if attempted.len()==16 {return Err(ConnectError::ResourceLimit);}attempted.push((target.router_id,address));
                    observation.entering(super::connect_failure_detail::ConnectFailureStep::Tcp);
                    let address_end = share(target_end, (count - pos).min(17 - attempted.len()));
                    let tcp = async {
                        let deadline = address_end;
                        #[cfg(test)]if let Some(gate)=policy.test_connect_gate.as_ref().filter(|_| index == 0){gate.pause(owner,scope,super::connect_failure_detail::ConnectFailureStep::Tcp,deadline).await?;}
                        poll_before(scope,TcpStream::connect(address),deadline).await
                    };
                    let io = match tokio::time::timeout_at(address_end.into(), tcp).await {
                        Ok(Ok(Ok(io))) => io,
                        Err(_) | Ok(Err(ConnectError::Timeout)) => {
                            last_timeout = Some(super::connect_failure_detail::ConnectFailureStep::Tcp);
                            continue;
                        }
                        Ok(Ok(Err(_))) => continue,
                        Ok(Err(e)) => return Err(e),
                    };
                    io.set_nodelay(true).map_err(|_|ConnectError::Io)?;
                    return ConnectedRouterIo::original(owner,scope,policy,index,io);
                }
            }
            if !scope.is_open() {return Err(ConnectError::Scope);}
            if let Some(step) = last_timeout {
                observation.entering(step);
                Err(ConnectError::Timeout)
            } else { Err(ConnectError::Io) }
        };
        let result=tokio::select! {biased; _=scope.closed()=>Err(ConnectError::Scope),
            result=tokio::time::timeout_at(deadline.into(),group)=>result.unwrap_or(Err(ConnectError::Timeout))};
        if let Err(error)=&result{observation.finish(*error);}
        result
    }
}

#[cfg(test)]
#[path="router_connector_tests.rs"]
mod tests;
