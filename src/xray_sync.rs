//! Pure state machine for mirroring panel users into the local Xray sidecar.
//!
//! The Xray API updates inbound users, outbounds and routing rules as
//! separate calls without a transaction. This module owns the local,
//! deterministic state used by the future API client to prepare, activate,
//! disable and reconcile one user.

#![allow(dead_code)]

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
    #[error("object updates are only allowed while preparing or reconciling")]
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
        if !matches!(self.state, SyncState::Preparing | SyncState::Reconciling) {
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

#[cfg(test)]
mod tests {
    use super::{SyncError, SyncObject, SyncRecord, SyncState};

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
}
