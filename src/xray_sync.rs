//! Pure state machine for mirroring panel users into the local Xray sidecar.
//!
//! The Xray API updates inbound users, outbounds and routing rules as
//! separate calls without a transaction. This module owns the local,
//! deterministic state used by the future API client to prepare, activate,
//! disable and reconcile one user.

#![allow(dead_code)]

use anyhow::anyhow;
use uuid::Uuid;

/// Lifecycle of one panel user in the Xray sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    Absent,
    Preparing,
    Active,
    Disabling,
    Disabled,
    Error,
    Reconciling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncObject {
    InboundUser,
    Outbound,
    Routing,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SyncError {
    #[error("illegal sync transition {from:?} -> {to:?}")]
    IllegalTransition { from: SyncState, to: SyncState },
    #[error("cannot activate before inbound user, outbound and routing exist")]
    MissingObjects,
    #[error("object updates are only allowed while preparing, reconciling or disabling")]
    ObjectUpdateNotAllowed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRecord {
    pub user_id: i32,
    pub generation: u64,
    pub state: SyncState,
    pub inbound_user: bool,
    pub outbound: bool,
    pub routing: bool,
}

impl SyncRecord {
    #[must_use]
    pub fn new(user_id: i32) -> Self {
        Self {
            user_id,
            generation: 0,
            state: SyncState::Absent,
            inbound_user: false,
            outbound: false,
            routing: false,
        }
    }

    /// Stable Xray inbound email for this user.
    #[must_use]
    pub fn email(&self) -> String {
        format!("user:{}", self.user_id)
    }

    /// Stable outbound tag for this user.
    #[must_use]
    pub fn outbound_tag(&self) -> String {
        format!("xhttp-out-{}", self.user_id)
    }

    /// Stable routing rule tag for this user.
    #[must_use]
    pub fn routing_tag(&self) -> String {
        format!("xhttp-route-{}", self.user_id)
    }

    pub fn begin_prepare(&mut self, generation: u64) -> Result<(), SyncError> {
        match self.state {
            SyncState::Absent | SyncState::Disabled | SyncState::Error => {
                self.generation = generation;
                self.reset_objects();
                self.state = SyncState::Preparing;
                Ok(())
            }
            from => Err(SyncError::IllegalTransition {
                from,
                to: SyncState::Preparing,
            }),
        }
    }

    pub fn mark_object(&mut self, object: SyncObject, present: bool) -> Result<(), SyncError> {
        if !matches!(
            self.state,
            SyncState::Preparing | SyncState::Reconciling | SyncState::Disabling
        ) {
            return Err(SyncError::ObjectUpdateNotAllowed);
        }
        match object {
            SyncObject::InboundUser => self.inbound_user = present,
            SyncObject::Outbound => self.outbound = present,
            SyncObject::Routing => self.routing = present,
        }
        Ok(())
    }

    pub fn mark_active(&mut self) -> Result<(), SyncError> {
        if !matches!(self.state, SyncState::Preparing | SyncState::Reconciling) {
            return Err(SyncError::IllegalTransition {
                from: self.state,
                to: SyncState::Active,
            });
        }
        if !(self.inbound_user && self.outbound && self.routing) {
            return Err(SyncError::MissingObjects);
        }
        self.state = SyncState::Active;
        Ok(())
    }

    pub fn begin_disable(&mut self) -> Result<(), SyncError> {
        match self.state {
            SyncState::Active | SyncState::Reconciling => {
                self.state = SyncState::Disabling;
                Ok(())
            }
            from => Err(SyncError::IllegalTransition {
                from,
                to: SyncState::Disabling,
            }),
        }
    }

    pub fn mark_disabled(&mut self) -> Result<(), SyncError> {
        if self.state != SyncState::Disabling {
            return Err(SyncError::IllegalTransition {
                from: self.state,
                to: SyncState::Disabled,
            });
        }
        self.reset_objects();
        self.state = SyncState::Disabled;
        Ok(())
    }

    pub fn fail(&mut self) {
        self.state = SyncState::Error;
    }

    pub fn begin_reconcile(&mut self) -> Result<(), SyncError> {
        if self.state != SyncState::Error {
            return Err(SyncError::IllegalTransition {
                from: self.state,
                to: SyncState::Reconciling,
            });
        }
        self.state = SyncState::Reconciling;
        Ok(())
    }

    fn reset_objects(&mut self) {
        self.inbound_user = false;
        self.outbound = false;
        self.routing = false;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UserSpec<'a> {
    pub user_id: i32,
    pub uuid: Uuid,
    pub bridge_port: u16,
    pub encryption: &'a str,
}

impl UserSpec<'_> {
    #[must_use]
    pub fn record(&self) -> SyncRecord {
        SyncRecord::new(self.user_id)
    }
}

/// Local Xray control-plane calls for one node.
///
/// Implementations must be idempotent: adding an existing object or removing
/// a missing object must not fail. The real implementation talks to the
/// loopback Xray API; tests use an in-memory fake.
///
/// The `*_fresh` methods skip the remove-before-add upsert and are only used
/// when the sidecar is known to have restarted empty; they default to the
/// upsert so existing implementations stay correct.
pub trait XrayApi: Send + Sync {
    /// Upsert an outbound; implementations remove any object with the same tag
    /// first so replaying the user set after an Xray restart is safe.
    async fn add_outbound(
        &self,
        tag: &str,
        uuid: Uuid,
        bridge_port: u16,
        encryption: &str,
    ) -> anyhow::Result<()>;
    async fn remove_outbound(&self, tag: &str) -> anyhow::Result<()>;
    async fn add_routing(&self, tag: &str, email: &str, outbound_tag: &str) -> anyhow::Result<()>;
    async fn remove_routing(&self, tag: &str) -> anyhow::Result<()>;
    /// Upsert an inbound user; implementations remove the email first.
    async fn add_inbound_user(&self, email: &str, uuid: Uuid) -> anyhow::Result<()>;
    async fn remove_inbound_user(&self, email: &str) -> anyhow::Result<()>;
    async fn inbound_users_count(&self, inbound_tag: &str) -> anyhow::Result<u64>;
    async fn inbound_users(&self, inbound_tag: &str) -> anyhow::Result<Vec<String>>;

    /// Add-only variants for the "sidecar restarted empty" rebuild fast path.
    async fn add_outbound_fresh(
        &self,
        tag: &str,
        uuid: Uuid,
        bridge_port: u16,
        encryption: &str,
    ) -> anyhow::Result<()> {
        self.add_outbound(tag, uuid, bridge_port, encryption).await
    }

    async fn add_routing_fresh(
        &self,
        tag: &str,
        email: &str,
        outbound_tag: &str,
    ) -> anyhow::Result<()> {
        self.add_routing(tag, email, outbound_tag).await
    }

    async fn add_inbound_user_fresh(&self, email: &str, uuid: Uuid) -> anyhow::Result<()> {
        self.add_inbound_user(email, uuid).await
    }
}

pub struct XraySync<A> {
    api: A,
}

impl<A: XrayApi> XraySync<A> {
    #[must_use]
    pub fn new(api: A) -> Self {
        Self { api }
    }

    #[must_use]
    pub fn api(&self) -> &A {
        &self.api
    }

    pub async fn ensure_user(
        &self,
        record: &mut SyncRecord,
        spec: &UserSpec<'_>,
        generation: u64,
    ) -> anyhow::Result<()> {
        self.ensure_user_with(record, spec, generation, false).await
    }

    /// Add-only fast path for a sidecar that restarted with an empty user set:
    /// skips the remove-before-add upsert (3 RPC per user instead of 6).
    pub async fn ensure_user_add_only(
        &self,
        record: &mut SyncRecord,
        spec: &UserSpec<'_>,
        generation: u64,
    ) -> anyhow::Result<()> {
        self.ensure_user_with(record, spec, generation, true).await
    }

    async fn ensure_user_with(
        &self,
        record: &mut SyncRecord,
        spec: &UserSpec<'_>,
        generation: u64,
        add_only: bool,
    ) -> anyhow::Result<()> {
        match record.state {
            SyncState::Active => return Ok(()),
            SyncState::Absent | SyncState::Disabled | SyncState::Error => {
                record.begin_prepare(generation)?;
            }
            SyncState::Preparing | SyncState::Reconciling => {}
            SyncState::Disabling => {
                return Err(anyhow!(
                    "cannot prepare user {} while it is being disabled",
                    spec.user_id
                ));
            }
        }
        let result = self.ensure_user_steps(record, spec, add_only).await;
        if let Err(error) = result {
            self.compensate(record).await;
            record.fail();
            return Err(error);
        }
        record.mark_active()?;
        Ok(())
    }

    async fn ensure_user_steps(
        &self,
        record: &mut SyncRecord,
        spec: &UserSpec<'_>,
        add_only: bool,
    ) -> anyhow::Result<()> {
        if !record.outbound {
            if add_only {
                self.api
                    .add_outbound_fresh(
                        &record.outbound_tag(),
                        spec.uuid,
                        spec.bridge_port,
                        spec.encryption,
                    )
                    .await?;
            } else {
                self.api
                    .add_outbound(
                        &record.outbound_tag(),
                        spec.uuid,
                        spec.bridge_port,
                        spec.encryption,
                    )
                    .await?;
            }
            record.mark_object(SyncObject::Outbound, true)?;
        }
        if !record.routing {
            if add_only {
                self.api
                    .add_routing_fresh(
                        &record.routing_tag(),
                        &record.email(),
                        &record.outbound_tag(),
                    )
                    .await?;
            } else {
                self.api
                    .add_routing(
                        &record.routing_tag(),
                        &record.email(),
                        &record.outbound_tag(),
                    )
                    .await?;
            }
            record.mark_object(SyncObject::Routing, true)?;
        }
        if !record.inbound_user {
            if add_only {
                self.api
                    .add_inbound_user_fresh(&record.email(), spec.uuid)
                    .await?;
            } else {
                self.api
                    .add_inbound_user(&record.email(), spec.uuid)
                    .await?;
            }
            record.mark_object(SyncObject::InboundUser, true)?;
        }
        Ok(())
    }

    pub async fn disable_user(&self, record: &mut SyncRecord) -> anyhow::Result<()> {
        match record.state {
            SyncState::Disabled | SyncState::Absent => return Ok(()),
            SyncState::Active => record.begin_disable()?,
            SyncState::Error => {
                record.begin_reconcile()?;
                record.begin_disable()?;
            }
            SyncState::Reconciling => record.begin_disable()?,
            SyncState::Disabling => {}
            SyncState::Preparing => {
                return Err(anyhow!(
                    "cannot disable user {} while it is being prepared",
                    record.user_id
                ));
            }
        }
        if let Err(error) = self.disable_user_steps(record).await {
            record.fail();
            return Err(error);
        }
        record.mark_disabled()?;
        Ok(())
    }

    async fn disable_user_steps(&self, record: &mut SyncRecord) -> anyhow::Result<()> {
        if record.inbound_user {
            self.api.remove_inbound_user(&record.email()).await?;
            record.mark_object(SyncObject::InboundUser, false)?;
        }
        if record.routing {
            self.api.remove_routing(&record.routing_tag()).await?;
            record.mark_object(SyncObject::Routing, false)?;
        }
        if record.outbound {
            self.api.remove_outbound(&record.outbound_tag()).await?;
            record.mark_object(SyncObject::Outbound, false)?;
        }
        Ok(())
    }

    async fn compensate(&self, record: &mut SyncRecord) {
        if record.inbound_user && self.api.remove_inbound_user(&record.email()).await.is_ok() {
            let _ = record.mark_object(SyncObject::InboundUser, false);
        }
        if record.routing && self.api.remove_routing(&record.routing_tag()).await.is_ok() {
            let _ = record.mark_object(SyncObject::Routing, false);
        }
        if record.outbound
            && self
                .api
                .remove_outbound(&record.outbound_tag())
                .await
                .is_ok()
        {
            let _ = record.mark_object(SyncObject::Outbound, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SyncError, SyncObject, SyncRecord, SyncState, UserSpec, XrayApi, XraySync};
    use anyhow::anyhow;
    use std::sync::Mutex;
    use uuid::Uuid;

    fn prepared(user_id: i32) -> SyncRecord {
        let mut record = SyncRecord::new(user_id);
        record.begin_prepare(7).unwrap();
        record
    }

    #[test]
    fn tags_are_stable_and_do_not_contain_external_identity() {
        let record = SyncRecord::new(42);
        assert_eq!(record.email(), "user:42");
        assert_eq!(record.outbound_tag(), "xhttp-out-42");
        assert_eq!(record.routing_tag(), "xhttp-route-42");
    }

    #[test]
    fn prepare_activate_disable_cycle() {
        let mut record = prepared(42);
        assert_eq!(record.state, SyncState::Preparing);
        for object in [
            SyncObject::Outbound,
            SyncObject::Routing,
            SyncObject::InboundUser,
        ] {
            record.mark_object(object, true).unwrap();
        }
        record.mark_active().unwrap();
        assert_eq!(record.state, SyncState::Active);

        record.begin_disable().unwrap();
        record.mark_disabled().unwrap();
        assert_eq!(record.state, SyncState::Disabled);
        assert!(!record.inbound_user && !record.outbound && !record.routing);
    }

    #[test]
    fn activation_requires_all_three_objects() {
        let mut record = prepared(42);
        record.mark_object(SyncObject::Outbound, true).unwrap();
        record.mark_object(SyncObject::Routing, true).unwrap();
        assert_eq!(record.mark_active(), Err(SyncError::MissingObjects));

        record.mark_object(SyncObject::InboundUser, true).unwrap();
        record.mark_active().unwrap();
    }

    #[test]
    fn illegal_transitions_are_rejected() {
        let mut record = SyncRecord::new(42);
        assert!(matches!(
            record.mark_active(),
            Err(SyncError::IllegalTransition { .. })
        ));
        assert!(matches!(
            record.begin_disable(),
            Err(SyncError::IllegalTransition { .. })
        ));
        assert!(matches!(
            record.begin_reconcile(),
            Err(SyncError::IllegalTransition { .. })
        ));
        assert!(matches!(
            record.mark_object(SyncObject::Outbound, true),
            Err(SyncError::ObjectUpdateNotAllowed)
        ));
    }

    #[test]
    fn error_reconcile_can_reactivate_or_disable() {
        let mut record = prepared(42);
        record.fail();
        assert_eq!(record.state, SyncState::Error);
        record.begin_reconcile().unwrap();
        record.mark_object(SyncObject::Outbound, true).unwrap();
        record.mark_object(SyncObject::Routing, true).unwrap();
        record.mark_object(SyncObject::InboundUser, true).unwrap();
        record.mark_active().unwrap();
        assert_eq!(record.state, SyncState::Active);

        record.fail();
        record.begin_reconcile().unwrap();
        record.begin_disable().unwrap();
        record.mark_disabled().unwrap();
        assert_eq!(record.state, SyncState::Disabled);
    }

    #[derive(Default)]
    struct FakeApi {
        calls: Mutex<Vec<String>>,
        fail_on: Option<&'static str>,
    }

    impl FakeApi {
        fn record(&self, call: String) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(call.clone());
            if self.fail_on == Some(call.as_str()) {
                return Err(anyhow!("injected failure: {call}"));
            }
            Ok(())
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn clear(&self) {
            self.calls.lock().unwrap().clear();
        }
    }

    impl XrayApi for FakeApi {
        async fn add_outbound(
            &self,
            tag: &str,
            _uuid: Uuid,
            _bridge_port: u16,
            _encryption: &str,
        ) -> anyhow::Result<()> {
            self.record(format!("add-out:{tag}"))
        }

        async fn remove_outbound(&self, tag: &str) -> anyhow::Result<()> {
            self.record(format!("remove-out:{tag}"))
        }

        async fn add_routing(
            &self,
            tag: &str,
            email: &str,
            outbound_tag: &str,
        ) -> anyhow::Result<()> {
            self.record(format!("add-route:{tag}:{email}:{outbound_tag}"))
        }

        async fn remove_routing(&self, tag: &str) -> anyhow::Result<()> {
            self.record(format!("remove-route:{tag}"))
        }

        async fn add_inbound_user(&self, email: &str, _uuid: Uuid) -> anyhow::Result<()> {
            self.record(format!("add-user:{email}"))
        }

        async fn remove_inbound_user(&self, email: &str) -> anyhow::Result<()> {
            self.record(format!("remove-user:{email}"))
        }

        async fn inbound_users_count(&self, _inbound_tag: &str) -> anyhow::Result<u64> {
            Ok(0)
        }

        async fn inbound_users(&self, _inbound_tag: &str) -> anyhow::Result<Vec<String>> {
            Ok(Vec::new())
        }
    }

    fn spec() -> UserSpec<'static> {
        UserSpec {
            user_id: 7,
            uuid: Uuid::nil(),
            bridge_port: 21011,
            encryption: "mlkem768x25519plus.native.1rtt.test",
        }
    }

    #[tokio::test]
    async fn ensure_user_orders_calls_and_is_idempotent() {
        let sync = XraySync::new(FakeApi::default());
        let spec = spec();
        let mut record = spec.record();
        sync.ensure_user(&mut record, &spec, 1).await.unwrap();
        assert_eq!(record.state, SyncState::Active);
        assert_eq!(
            sync.api.calls(),
            vec![
                "add-out:xhttp-out-7".to_owned(),
                "add-route:xhttp-route-7:user:7:xhttp-out-7".to_owned(),
                "add-user:user:7".to_owned(),
            ]
        );
        sync.ensure_user(&mut record, &spec, 2).await.unwrap();
        assert_eq!(sync.api.calls().len(), 3);
    }

    #[tokio::test]
    async fn ensure_user_compensates_on_failure() {
        let sync = XraySync::new(FakeApi {
            fail_on: Some("add-user:user:7"),
            ..FakeApi::default()
        });
        let spec = spec();
        let mut record = spec.record();
        assert!(sync.ensure_user(&mut record, &spec, 1).await.is_err());
        assert_eq!(record.state, SyncState::Error);
        assert!(!record.inbound_user && !record.routing && !record.outbound);
        assert_eq!(
            sync.api.calls(),
            vec![
                "add-out:xhttp-out-7".to_owned(),
                "add-route:xhttp-route-7:user:7:xhttp-out-7".to_owned(),
                "add-user:user:7".to_owned(),
                "remove-route:xhttp-route-7".to_owned(),
                "remove-out:xhttp-out-7".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn disable_user_removes_in_reverse_order() {
        let sync = XraySync::new(FakeApi::default());
        let spec = spec();
        let mut record = spec.record();
        sync.ensure_user(&mut record, &spec, 1).await.unwrap();
        sync.api.clear();
        sync.disable_user(&mut record).await.unwrap();
        assert_eq!(record.state, SyncState::Disabled);
        assert_eq!(
            sync.api.calls(),
            vec![
                "remove-user:user:7".to_owned(),
                "remove-route:xhttp-route-7".to_owned(),
                "remove-out:xhttp-out-7".to_owned(),
            ]
        );
    }
}
