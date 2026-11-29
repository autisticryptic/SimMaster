//! Jegotrip hosting adapter contracts established from offline APK analysis.
//!
//! Account-login UI is optional when the user supplies an existing SDK session
//! credential and gateway credential. They are two separate authentication
//! layers, neither is IMS AKA. No Android library is loaded here and no guessed
//! HTTP/SIP transport is provided. A real backend must implement the SDK path
//! before this provider can be installed as available.
pub mod batch_scheduler;
mod ue_alias_data;
mod ue_alias_action;
mod ue_alias_login;
mod ue_realm;
mod ue_batch_query;
mod ue_batch_read;
mod ue_preempt;
mod batch_retention;
pub mod arc_protocol;
mod direct_history;
#[cfg(test)]
pub(crate) mod long_reception_test_support;
pub mod arc_session;
pub mod account_config;
pub mod account_store;
pub mod account_inbox;
mod offline_inbox;
pub mod account_sms;
pub mod smgw_text;
pub mod account_runtime;
pub(crate) mod app_login;
pub mod account_runs;
pub mod account_notifications;
pub mod account_call_notifications;
pub(crate) mod call_settings;
pub(crate) mod account_calls;
pub mod account_call_history;
pub(crate) mod message_provider;
#[cfg(test)]
pub(crate) mod account_test_support;
#[cfg(test)]
pub(crate) mod account_call_test_support;
pub mod credentials;
pub mod controller;
pub mod offline_backend;
pub mod packet_stream;
pub mod packet_transport;
pub mod router_packets;
pub mod native_events;
pub(crate) mod native_receiver;
pub(crate) mod native_invite_notifications;
pub(crate) mod native_invite_receipts;
pub(crate) mod im_data;
pub(crate) mod im_text;
pub(crate) mod im_info;
pub(crate) mod im_content;
pub(crate) mod group_directory_data;
pub(crate) mod group_relation_updates;
pub(crate) mod group_management;
pub(crate) mod group_create;
pub(crate) mod group_owner_only;
pub(super) mod group_create_store;
pub(super) mod group_create_read;
pub(super) mod group_management_store;
pub(crate) mod buddy_relation_check;
pub(crate) mod group_events;
mod group_event_delivery;
pub(crate) mod group_event_inbox;
mod group_event_packets;
pub(crate) mod org_relation_sync;
pub(crate) mod org_relation_inbox;
pub(crate) mod relation_roster;
pub(crate) mod relation_update_policy;
pub(crate) mod relation_journal;
#[cfg(test)]
pub(crate) mod group_owner_only_test_support;
#[cfg(test)]
pub(crate) mod session_alias_account_peer;
#[cfg(test)]
pub(crate) mod relation_http_test_peer;
mod rpc_relation_update;
pub(crate) mod im_status;
mod im_status_delivery;
pub(crate) mod im_receive_state;
pub(crate) mod rpc_im;
mod im_read_interest;
pub(crate) mod im_sync_policy;
mod im_receipt_policy;
mod im_user_read_policy;
mod im_read_status_policy;
mod im_send_policy;
mod im_send_data;
mod rpc_im_send;
mod im_user_read_data;
mod im_user_read_rpc;
mod user_entry_data;
mod user_entry_reference;
mod user_entry_ownership;
mod native_rpc_budget;
mod user_entry_io;
mod user_entry_target;
mod user_entry_client_target;
mod user_entry_client;
mod client_user_entry_encoding;
mod client_packet_retention;
mod user_entry_rpc;
mod user_entry_local;
mod user_entry_action;
pub use user_entry_action::{valid_user_entry_recipient,valid_user_read_recipient};
mod rpc_im_received;
pub(crate) mod im_delivery;
pub(crate) mod im_inbox;
pub mod rpc_arguments;
pub mod rpc_calls;
pub mod call_binding;
pub mod call_delivery;
pub mod call_control;
pub mod rpc_endpoint;
pub mod raw_arc_audio;
pub mod tcp_mpath;
pub(crate) mod native_audio_sdp;
pub(crate) mod tcp_mpath_audio;
pub mod media_endpoint;
pub(crate) mod media_endpoint_runtime;
#[cfg(test)]
pub(crate) mod media_test_support;
pub mod rpc_batch;
pub mod rpc_bootstrap;
pub mod rpc_envelope;
pub mod rpc_incoming;
pub(crate) mod rpc_client_ex;
pub mod rpc_offline;
pub(crate) mod rpc_alive;
pub mod rpc_login;
pub mod rpc_logout;
pub mod rpc_pending;
pub mod rpc_stream;
pub mod session;
pub mod transport_packets;
pub mod tls_engine;
mod tls_failure_detail;
mod connect_failure_detail;
#[cfg(test)]
pub(crate) mod router_connect_detail_test_gate;
#[cfg(test)]
pub(crate) mod connect_phase_test_support;
pub mod tls_plaintext;
pub mod transport_actor;
pub mod runtime_connector;
pub(crate) mod router_connector;
pub(crate) mod router_runtime;
pub mod runtime_provision;
pub mod startup_diagnostics;
pub(crate) mod native_call_lifecycle;
pub(crate) mod alive_profile;
pub(crate) mod alive_session;
pub(crate) mod alive_io;
pub(crate) mod alive_runtime;
pub mod runtime_backend;
pub mod legacy_config;
pub mod object_reference;
pub mod deployment;
pub mod native_router;
pub(crate) mod native_routing;
pub(crate) mod router_ports;
pub(crate) mod router_control;
pub(crate) mod router_peer;
pub(crate) mod router_timing;
pub mod native_channel;
pub(crate) mod netstream_records;
pub(crate) mod reliable_channel;
pub(crate) mod channel_session;
pub(crate) mod netstream_runtime;
pub(crate) mod common_compression;
pub(crate) mod common_packets;
pub(crate) mod common_control;
pub(crate) mod common_runtime;

// Keep the existing API/provider id stable while moving the implementation.
pub const PROVIDER_ID: &str = "app_voice";
pub const LABEL: &str = "无忧行 / 应用语音";

/// Implemented operations, not current account readiness or a billing grant.
/// Outbound interfaces deliberately do not appear in this list.
pub(crate) const BASIC_INBOUND_OPERATIONS: &[crate::connectivity::app_voice::registry::ProviderOperation] = &[
    crate::connectivity::app_voice::registry::ProviderOperation::IncomingCall,
    crate::connectivity::app_voice::registry::ProviderOperation::AnswerCall,
    crate::connectivity::app_voice::registry::ProviderOperation::HangupCall,
    crate::connectivity::app_voice::registry::ProviderOperation::BidirectionalAudio,
    crate::connectivity::app_voice::registry::ProviderOperation::IncomingMessage,
    crate::connectivity::app_voice::registry::ProviderOperation::MessageHistory,
    crate::connectivity::app_voice::registry::ProviderOperation::MessageNotification,
    crate::connectivity::app_voice::registry::ProviderOperation::IncomingTrunk,
];

#[cfg(test)]
mod tests;
