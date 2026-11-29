//! Private DATA for one complete AID set, not an actor/action, realm assertion,
//! resolver receipt, member rewrite or WRITE grant. No network entry point.
//! The caller must separately prove current UserEntry/realm/intent and bind an
//! actual single RPC. This layer never combines singleton results or accepts
//! a partial map as permission to create a group.
use super::{Aid, AidKind, AidUidEntry, compare, decode_aid_to_uid, MAX_AIDS};
use crate::connectivity::app_voice::providers::jegotrip::{native_rpc_budget::NativeRpcReservation,
    rpc_pending::RpcConnectionScope, rpc_stream::{CodecError, RpcBytes, RpcProperty, Writer, MAX_FIELD_BYTES, MAX_MAP_ENTRIES, MAX_STREAM_BYTES}};
use std::{fmt, mem::size_of, sync::Arc};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum BatchDataError { Scope, InvalidRequest, Capacity, Protocol, Rejected, Unrequested, Ambiguous, Incomplete }
struct OwnedAid { kind: AidKind, value: Zeroizing<Vec<u8>> }
impl OwnedAid { fn borrowed(&self) -> Aid<'_> { Aid { kind: self.kind, value: &self.value } } }
pub(in super::super) struct BatchAidData {
    scope: RpcConnectionScope, aids: Vec<OwnedAid>, arguments: RpcBytes, _charge: Arc<NativeRpcReservation>,
}
impl fmt::Debug for BatchAidData { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("BatchAidData(<redacted>)") } }
impl BatchAidData {
    /// Scope is only the original shared resource/liveness boundary. It is NOT
    /// authentication; no Realm, Query, UID-local input or public DTO is minted.
    pub(in super::super) fn capture(scope: &RpcConnectionScope, aids: &[Aid<'_>]) -> Result<Arc<Self>, BatchDataError> {
        if !scope.is_open() || scope.session_revoked() { return Err(BatchDataError::Scope); }
        if aids.is_empty() || aids.len() > MAX_AIDS { return Err(BatchDataError::InvalidRequest); }
        let mut wire = 9usize;
        let mut values = 0usize;
        for (i, aid) in aids.iter().enumerate() {
            if aid.kind() == AidKind::Uid || Aid::original(aid.kind(), aid.value()).is_err()
                || aids[..i].iter().any(|a| compare(a, aid).is_eq()) { return Err(BatchDataError::InvalidRequest); }
            values = values.checked_add(aid.value().len()).ok_or(BatchDataError::Capacity)?;
            wire = wire.checked_add(8).and_then(|n|n.checked_add(aid.kind().bytes().len()))
                .and_then(|n|n.checked_add(aid.value().len())).ok_or(BatchDataError::Capacity)?;
        }
        if wire > MAX_FIELD_BYTES { return Err(BatchDataError::Capacity); }
        let peak = wire.checked_add(values).and_then(|n|n.checked_add(aids.len()*size_of::<OwnedAid>()))
            .and_then(|n|n.checked_add(size_of::<Self>()+128)).ok_or(BatchDataError::Capacity)?;
        let charge = scope.reserve_native_rpc(peak).map_err(|e| if e == CodecError::TooLarge { BatchDataError::Capacity } else { BatchDataError::Scope })?;
        let mut owned = Vec::with_capacity(aids.len());
        for aid in aids { owned.push(OwnedAid { kind: aid.kind(), value: Zeroizing::new(aid.value().to_vec()) }); }
        owned.sort_unstable_by(|a,b|compare(&a.borrowed(),&b.borrowed()));
        let mut writer = Writer::versioned_measured(wire).map_err(|_|BatchDataError::Capacity)?;
        writer.u32(owned.len() as u32).map_err(|_|BatchDataError::Capacity)?;
        for aid in &owned { writer.bytes(aid.kind.bytes()).map_err(|_|BatchDataError::Capacity)?; writer.bytes(&aid.value).map_err(|_|BatchDataError::Capacity)?; }
        if !scope.is_open() || scope.session_revoked() { return Err(BatchDataError::Scope); }
        Ok(Arc::new(Self { scope: scope.clone(), aids: owned, arguments: writer.finish(), _charge: charge }))
    }
    fn live(&self) -> bool { self.scope.is_open() && !self.scope.session_revoked() && self._charge.belongs_to(&self.scope) }
    pub(in super::super) fn arguments(&self) -> Option<&RpcBytes> { self.live().then_some(&self.arguments) }
    // Immutable bytes retained by an already-owned mixed frame, not admission
    // to a new call. Consumers must separately check their live request brand.
    pub(in super::super) fn retained_arguments(&self)->&[u8]{self.arguments.expose_to_transport()}
    fn index(&self, aid: Aid<'_>) -> Result<usize, usize> { self.aids.binary_search_by(|a|compare(&a.borrowed(),&aid)) }
    /// Decode exactly one full response and cover every requested (kind,value)
    /// once. UID is the map key. Duplicate UID, pair ambiguity, foreign/omitted
    /// pairs and an invalid footer all reject the entire result.
    pub(in super::super) fn complete(self: &Arc<Self>, code: u32, bytes: &[u8]) -> Result<CompleteAidMap, BatchDataError> {
        if !self.live() { return Err(BatchDataError::Scope); }
        if code != 0 { return Err(BatchDataError::Rejected); }
        if bytes.len() > MAX_STREAM_BYTES { return Err(BatchDataError::Capacity); }
        // This new batch boundary requires canonical bool bytes. Do not change
        // the legacy decoder's nonzero-is-true behaviour for existing callers.
        if bytes.get(1).is_some_and(|v| *v > 1) { return Err(BatchDataError::Protocol); }
        // The unchanged decoder allocates borrowed entry/footer vectors. Charge
        // their full bounds plus output slots/UID bytes BEFORE decoding/copying.
        let models = MAX_AIDS*(size_of::<AidUidEntry<'_>>()+size_of::<Option<&[u8]>>()+size_of::<Zeroizing<Vec<u8>>>())
            + MAX_MAP_ENTRIES*size_of::<RpcProperty<'_>>();
        let peak = bytes.len().checked_add(models).and_then(|n|n.checked_add(size_of::<CompleteAidMap>()+128)).ok_or(BatchDataError::Capacity)?;
        let charge = self.scope.reserve_native_rpc(peak).map_err(|e| if e == CodecError::TooLarge { BatchDataError::Capacity } else { BatchDataError::Scope })?;
        let data = decode_aid_to_uid(code, bytes).map_err(|_|BatchDataError::Protocol)?;
        if !data.accepted { return Err(BatchDataError::Rejected); }
        let mut matched = vec![None; self.aids.len()];
        for entry in &data.entries {
            let index = self.index(entry.aid).map_err(|_|BatchDataError::Unrequested)?;
            if matched[index].replace(entry.uid).is_some() { return Err(BatchDataError::Ambiguous); }
        }
        if matched.iter().any(Option::is_none) { return Err(BatchDataError::Incomplete); }
        let mut uids = Vec::with_capacity(matched.len());
        for uid in matched { uids.push(Zeroizing::new(uid.ok_or(BatchDataError::Incomplete)?.to_vec())); }
        if !self.live() { return Err(BatchDataError::Scope); }
        Ok(CompleteAidMap { batch: self.clone(), uids, _charge: charge })
    }
}
pub(in super::super) struct CompleteAidMap { batch: Arc<BatchAidData>, uids: Vec<Zeroizing<Vec<u8>>>, _charge: Arc<NativeRpcReservation> }
impl fmt::Debug for CompleteAidMap { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("CompleteAidMap(<redacted>)") } }
impl CompleteAidMap {
    // Pointer equality intentionally forbids rebinding even equal input bytes
    // to a new preparation. Still only DATA: no method here constructs a grant.
    pub(in super::super) fn count_for(&self, batch: &Arc<BatchAidData>) -> Option<usize> {
        (Arc::ptr_eq(batch,&self.batch) && batch.live()).then_some(self.uids.len())
    }
    pub(in super::super) fn uid_for(&self, batch: &Arc<BatchAidData>, aid: Aid<'_>) -> Option<&[u8]> {
        self.count_for(batch)?; let i=batch.index(aid).ok()?;Some(self.uids[i].as_slice())
    }
}
