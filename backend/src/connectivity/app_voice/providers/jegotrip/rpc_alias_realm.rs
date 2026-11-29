//! A negative-only fence for the original provisioned alias context. These
//! properties are not a new realm grant, routing input, or configuration API.
use super::*;
use super::super::batch_scheduler::AliasOrigin;
impl ArcRpcSession {
    pub(in super::super) fn prepare_alias_bound_login(&mut self, source: &Arc<AliasOrigin>, inputs: ArcLoginInputs<'_>, routing: &[RpcProperty<'_>])
        -> Result<(i32,RpcBytes),CodecError> {
        if !self.can_arm_native_receivers() || self.alias_source.is_some() || !source.matches(&self.owner,&self.connection)
            || !source.domain_basis_is(inputs.domain_name) || !source.account_current() { return Err(CodecError::InvalidField); }
        let install=source.begin_realm_install()?;
        let packet=self.prepare_login(inputs,routing)?;
        if let Err(error)=install.commit(){self.close();return Err(error);}
        // The source is already held by the original OfflineBackend. Retaining
        // a weak link here adds neither a second context nor an IO owner.
        self.alias_source=Some(Arc::downgrade(source));
        Ok(packet)
    }
    pub(super) fn observe_alias_properties(&self, properties: &[RpcProperty<'_>]) {
        if let Some(source)=self.alias_source.as_ref().and_then(std::sync::Weak::upgrade) {
            // Caller has consumed the matching original RPC and decoded its
            // successful full result/footer. No raw/unsolicited setter exists.
            source.observe_domain_basis(properties);
        }
    }
    pub(super) fn retire_alias_source(&mut self) {
        if let Some(source)=self.alias_source.take().and_then(|s|s.upgrade()) { source.retire(); }
    }
}
