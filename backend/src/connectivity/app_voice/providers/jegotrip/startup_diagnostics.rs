//! Finite original-scope startup diagnostics, never credentials or a grant.
//! Capturing/reading these values does not open IO, retire a scope, retry work,
//! alter an error, or restore readiness. Only first failure of this trace stays.
use super::{common_runtime::CommonIoError,netstream_runtime::NetstreamError,
    native_router::RouterConnectError,router_runtime::RouterIoError,
    rpc_pending::RpcConnectionScope,
    session::AttemptOwner,transport_actor::RuntimeError};
use serde::Serialize;
pub use super::tls_failure_detail::TlsFailureReason;
pub use super::connect_failure_detail::ConnectFailureStep;
use std::{fmt,sync::Mutex};

#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize)]
#[serde(rename_all="snake_case")]
pub enum StartupPhase { Bootstrap, Account }
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize)]
#[serde(rename_all="snake_case")]
pub enum StartupStage { Preparation, Attempt, RouterConnect, RouterTls, RouterControl, RouterIo, LogicalChannel, CommonFraming, AppConfig, SdkLogin }

#[derive(Clone, Copy)]
pub(super) enum LoginFailure { RpcError, Declined, InvalidFields, Malformed, ServerChanged, StateMismatch }

#[derive(Clone, Copy)]
pub(super) enum ConfigFailure {
    Reference, Submit, ResponseClosed, ResponseInvalid, UnexpectedEvent, Provision(super::runtime_provision::ProvisionError), Handoff,
    RpcError, Declined, MissingEntry, Malformed,
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize)]
pub struct StartupFailure {
    pub phase:StartupPhase,
    pub stage:StartupStage,
    pub code:&'static str,
}
impl StartupFailure {
    /// A definitive reply cannot be treated as a transport outage just
    /// because the outer login API reports a closed connection.
    pub(super) fn blocks_reconnect(&self) -> bool {
        self.stage == StartupStage::SdkLogin
        || (self.stage == StartupStage::AppConfig && self.code != "jegotrip_config_response_closed")
        || matches!(self.code, "jegotrip_router_control_rejected" | "jegotrip_router_assignment_rpc_error"
            | "jegotrip_router_assignment_declined" | "jegotrip_router_assignment_reason"
            | "jegotrip_router_assignment_invalid" | "jegotrip_router_assignment_hint_rejected"
            | "jegotrip_router_assignment_declined_again")
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize)]
pub struct StartupTlsDetail {pub phase:StartupPhase,pub reason:TlsFailureReason}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize)]
pub struct StartupConnectDetail {pub phase:StartupPhase,pub step:ConnectFailureStep}
#[derive(Clone,Copy,PartialEq,Eq)]
struct Failure {stage:StartupStage,code:&'static str,tls_reason:Option<super::tls_failure_detail::TlsFailureReason>,connect_step:Option<ConnectFailureStep>}

pub(crate) struct StartupTrace {
    owner:AttemptOwner,scope:RpcConnectionScope,first:Mutex<Option<Failure>>,
}
impl fmt::Debug for StartupTrace {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("StartupTrace(<redacted>)")}
}
impl StartupTrace {
    pub(super) fn original(owner:AttemptOwner,scope:RpcConnectionScope)->Self {
        Self {owner,scope,first:Mutex::new(None)}
    }
    fn record(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,failure:Failure) {
        // Errors often close their original scope before returning. History is
        // readable after that close, but never under a different owner/scope.
        if &self.owner!=owner || !self.scope.matches(scope) {return;}
        let mut first=self.first.lock().unwrap_or_else(|p|p.into_inner());
        if first.is_none() {*first=Some(failure);}
    }
    pub(super) fn snapshot(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,phase:StartupPhase)->Option<StartupFailure> {
        if &self.owner!=owner || !self.scope.matches(scope) {return None;}
        self.first.lock().unwrap_or_else(|p|p.into_inner()).map(|failure|StartupFailure {phase,stage:failure.stage,code:failure.code})
    }
    pub(super) fn tls_detail(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,phase:StartupPhase)->Option<StartupTlsDetail>{
        if &self.owner!=owner||!self.scope.matches(scope){return None;}
        self.first.lock().unwrap_or_else(|p|p.into_inner()).and_then(|failure|{
            (failure.stage==StartupStage::RouterTls).then_some(failure.tls_reason).flatten().map(|reason|StartupTlsDetail{phase,reason})
        })
    }
    pub(super) fn connect_detail(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,phase:StartupPhase)->Option<StartupConnectDetail>{
        if &self.owner!=owner||!self.scope.matches(scope){return None;}
        self.first.lock().unwrap_or_else(|p|p.into_inner()).and_then(|failure|{
            (failure.stage==StartupStage::RouterConnect&&failure.code=="jegotrip_connector_timeout").then_some(failure.connect_step).flatten().map(|step|StartupConnectDetail{phase,step})
        })
    }
    pub(super) fn app_config(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, failure: ConfigFailure) {
        let code = match failure {
            ConfigFailure::Reference => "jegotrip_config_entry_invalid",
            ConfigFailure::Submit => "jegotrip_config_submit_failed",
            ConfigFailure::ResponseClosed => "jegotrip_config_response_closed",
            ConfigFailure::ResponseInvalid => "jegotrip_config_response_invalid",
            ConfigFailure::RpcError => "jegotrip_config_rpc_error",
            ConfigFailure::Declined => "jegotrip_config_declined",
            ConfigFailure::MissingEntry => "jegotrip_config_entry_missing",
            ConfigFailure::Malformed => "jegotrip_config_malformed",
            ConfigFailure::UnexpectedEvent => "jegotrip_config_event_invalid",
            ConfigFailure::Provision(reason) => reason.code(),
            ConfigFailure::Handoff => "jegotrip_config_handoff_failed",
        };
        self.record(owner, scope, Failure { stage: StartupStage::AppConfig, code, tls_reason: None, connect_step: None });
    }
    pub(super) fn login(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, failure: LoginFailure) {
        let code = match failure {
            LoginFailure::RpcError => "jegotrip_login_rpc_error",
            LoginFailure::Declined => "jegotrip_login_declined",
            LoginFailure::InvalidFields => "jegotrip_login_fields_invalid",
            LoginFailure::Malformed => "jegotrip_login_malformed",
            LoginFailure::ServerChanged => "jegotrip_login_server_changed",
            LoginFailure::StateMismatch => "jegotrip_login_state_mismatch",
        };
        self.record(owner, scope, Failure {stage: StartupStage::SdkLogin, code, tls_reason: None, connect_step: None});
    }
    pub(super) fn runtime(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,error:RuntimeError) {
        let code=match error {
            RuntimeError::Scope=>"jegotrip_startup_scope_invalid",RuntimeError::InvalidConfiguration=>"jegotrip_startup_configuration_invalid",
            RuntimeError::Backpressure=>"jegotrip_startup_backpressure",RuntimeError::Closed=>"jegotrip_startup_closed",
            RuntimeError::Cancelled=>"jegotrip_startup_cancelled",RuntimeError::Timeout=>"jegotrip_startup_timeout",
            RuntimeError::Io=>"jegotrip_startup_io_failed",RuntimeError::Protocol=>"jegotrip_startup_protocol_failed",
            RuntimeError::SessionRevoked=>"jegotrip_startup_session_revoked",RuntimeError::CallNotReady=>"jegotrip_startup_call_not_ready",
            RuntimeError::CallRejected=>"jegotrip_startup_call_rejected",RuntimeError::UnregistrationRejected=>"jegotrip_startup_unregister_rejected",
            RuntimeError::LoggedOut=>"jegotrip_startup_logged_out",RuntimeError::Tls(value)=>value.code(),
        };
        // A whole-attempt timeout/close is not proof of a precise network
        // stage. A more specific captured error, if any, keeps its first slot.
        let stage=match error {RuntimeError::Scope|RuntimeError::InvalidConfiguration=>StartupStage::Preparation,_=>StartupStage::Attempt};
        self.record(owner,scope,Failure {stage,code,tls_reason:None,connect_step:None});
    }
    pub(super) fn router(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,error:RouterIoError) {
        let mut failure=router_failure(error);
        if matches!(error,RouterIoError::Tls(super::tls_engine::TlsError::HandshakeFailed)){failure.tls_reason=scope.tls_detail_for(owner);}
        if matches!(error,RouterIoError::Connect(super::runtime_connector::ConnectError::Timeout)){failure.connect_step=scope.connect_timeout_for(owner);}
        self.record(owner,scope,failure);
    }
    pub(super) fn netstream(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,error:NetstreamError) {
        let code=match error {
            NetstreamError::Scope=>"jegotrip_logical_channel_closed",NetstreamError::Configuration=>"jegotrip_logical_channel_configuration_invalid",
            NetstreamError::Timeout=>"jegotrip_logical_channel_timeout",NetstreamError::Entropy=>"jegotrip_logical_channel_entropy_failed",
            NetstreamError::Router(value)=>router_failure(value).code,NetstreamError::Session(_)=>"jegotrip_logical_channel_session_failed",
        };
        self.record(owner,scope,Failure {stage:StartupStage::LogicalChannel,code,tls_reason:None,connect_step:None});
    }
    pub(super) fn common(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,error:CommonIoError) {
        let code=match error {
            CommonIoError::Scope=>"jegotrip_common_startup_closed",CommonIoError::Configuration=>"jegotrip_common_startup_configuration_invalid",
            CommonIoError::Timeout=>"jegotrip_common_startup_timeout",CommonIoError::Packet(_)=>"jegotrip_common_startup_packet_failed",
            CommonIoError::Control(_)=>"jegotrip_common_startup_control_failed",CommonIoError::Netstream(_)=>"jegotrip_common_startup_channel_failed",
        };
        self.record(owner,scope,Failure {stage:StartupStage::CommonFraming,code,tls_reason:None,connect_step:None});
    }
    pub(super) fn receive(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, error: CommonIoError) {
        use super::{channel_session::SessionError, common_control::ControlError, common_packets::CommonError,
            reliable_channel::ChannelError};
        let (stage, code) = match error {
            CommonIoError::Netstream(NetstreamError::Router(error)) => return self.router(owner, scope, error),
            CommonIoError::Netstream(NetstreamError::Session(error)) => (StartupStage::LogicalChannel, match error {
                SessionError::Channel(ChannelError::Timeout) => "jegotrip_logical_channel_timeout",
                SessionError::Channel(ChannelError::PeerReset) => "jegotrip_channel_peer_reset",
                SessionError::Channel(ChannelError::Protocol) => "jegotrip_channel_packet_invalid",
                SessionError::Channel(ChannelError::Unsupported) => "jegotrip_channel_packet_unsupported",
                SessionError::Channel(ChannelError::Window) => "jegotrip_channel_window_invalid",
                SessionError::Record(error) => error.code(),
                _ => "jegotrip_logical_channel_session_failed",
            }),
            CommonIoError::Netstream(error) => return self.netstream(owner, scope, error),
            CommonIoError::Control(ControlError::RemoteReleased) => (StartupStage::CommonFraming, "jegotrip_common_peer_release"),
            CommonIoError::Packet(CommonError::Compression(_)) => (StartupStage::CommonFraming, "jegotrip_common_compression_invalid"),
            CommonIoError::Packet(CommonError::Fragment) => (StartupStage::CommonFraming, "jegotrip_common_fragment_invalid"),
            CommonIoError::Control(ControlError::Timeout) | CommonIoError::Packet(CommonError::Timeout) =>
                (StartupStage::CommonFraming, "jegotrip_common_startup_timeout"),
            _ => return self.common(owner, scope, error),
        };
        self.record(owner, scope, Failure {stage, code, tls_reason: None, connect_step: None});
    }
    pub(super) fn rpc(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, error: super::arc_protocol::ProtocolError) {
        use super::arc_protocol::ProtocolError;
        let code = match error {
            ProtocolError::Rpc(error) => error.code(),
            ProtocolError::Transport(error) => error.code(),
            ProtocolError::Batch(_) => "jegotrip_common_batch_invalid",
        };
        self.record(owner, scope, Failure {stage: StartupStage::CommonFraming, code, tls_reason: None, connect_step: None});
    }
}
fn router_failure(error:RouterIoError)->Failure {
    let (stage,code)=match error {
        RouterIoError::Connect(value)=>(StartupStage::RouterConnect,value.code()),
        RouterIoError::Tls(value)=>(StartupStage::RouterTls,value.code()),
        RouterIoError::Control(value)=>(StartupStage::RouterControl,match value {
            RouterConnectError::Configuration=>"jegotrip_router_control_configuration_invalid",
            RouterConnectError::Pending=>"jegotrip_router_control_pending",RouterConnectError::Timeout=>"jegotrip_router_control_timeout",
            RouterConnectError::ClockRollback=>"jegotrip_router_control_clock_rollback",RouterConnectError::Rejected=>"jegotrip_router_control_rejected",
            RouterConnectError::AssignmentRpcError=>"jegotrip_router_assignment_rpc_error",
            RouterConnectError::AssignmentDeclined=>"jegotrip_router_assignment_declined",
            RouterConnectError::AssignmentReason=>"jegotrip_router_assignment_reason",
            RouterConnectError::AssignmentInvalid=>"jegotrip_router_assignment_invalid",
            RouterConnectError::AssignmentHintRejected=>"jegotrip_router_assignment_hint_rejected",
            RouterConnectError::AssignmentDeclinedAgain=>"jegotrip_router_assignment_declined_again",
            RouterConnectError::Protocol=>"jegotrip_router_control_protocol_failed",
        }),
        RouterIoError::Scope=>(StartupStage::RouterIo,"jegotrip_router_scope_closed"),RouterIoError::Io=>(StartupStage::RouterIo,"jegotrip_router_io_failed"),
        RouterIoError::Timeout=>(StartupStage::RouterIo,"jegotrip_router_timeout"),RouterIoError::Entropy=>(StartupStage::RouterIo,"jegotrip_router_entropy_failed"),
        RouterIoError::Configuration=>(StartupStage::RouterIo,"jegotrip_router_configuration_invalid"),
    };
    Failure {stage,code,tls_reason:None,connect_step:None}
}
