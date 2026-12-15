use std::sync::{
    LazyLock,
    atomic::{AtomicU64, Ordering},
};

use anyhow::{Context as _, Result, ensure};
use uuid::Uuid;

use crate::{channel::Scope, registry::Route};

pub(crate) fn transfer(current: u64, checkpoint: u64, ack: Option<u64>) -> Option<u64> {
    if ack != Some(checkpoint) {
        return None;
    }
    current.checked_add(1)
}

pub(crate) struct WindowAuthority {
    workspace: Uuid,
    scope: Scope,
    owner: Route,
}

impl WindowAuthority {
    pub(crate) fn new(workspace: Uuid, checkpoint: u64) -> Result<Self> {
        // v1 has no window field. Reserve its workspace slot for a process-unique
        // channel nonce and keep the actual workspace binding inside Rust.
        static NEXT_CHANNEL: LazyLock<AtomicU64> =
            LazyLock::new(|| AtomicU64::new((Uuid::new_v4().as_u128() & ((1 << 52) - 1)) as u64));
        let channel = NEXT_CHANNEL
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                (current < (1 << 53)).then_some(current + 1)
            })
            .map_err(|_| anyhow::anyhow!("About channel identifiers exhausted"))?;
        Ok(Self {
            workspace,
            scope: (channel, 1, checkpoint),
            owner: Route::Rust,
        })
    }

    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }

    pub(crate) fn acknowledge(
        &mut self,
        workspace: Uuid,
        (channel, generation, checkpoint): Scope,
    ) -> Result<()> {
        let (expected_channel, current, expected_checkpoint) = self.scope;
        ensure!(
            workspace == self.workspace
                && channel == expected_channel
                && generation == current
                && self.owner == Route::Rust,
            "Stale or duplicate About acknowledgement"
        );
        let next = transfer(current, expected_checkpoint, Some(checkpoint))
            .context("Invalid About checkpoint or exhausted generation")?;
        self.scope.1 = next;
        self.owner = Route::Experimental;
        Ok(())
    }

    pub(crate) fn disconnect(&mut self, lease: Scope) {
        if self.scope == lease && self.owner == Route::Experimental {
            self.owner = Route::Rust;
            // An exhausted window must never accept another replacement.
            self.scope.1 = self.scope.1.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_c_authority() {
        assert_eq!(transfer(3, 9, None), None);
        assert_eq!(transfer(3, 9, Some(8)), None);
        assert_eq!(transfer(3, 9, Some(9)), Some(4));
        assert_eq!(transfer(u64::MAX, 9, Some(9)), None);
    }

    #[test]
    fn gpui_c_authority_independent_windows() -> Result<()> {
        let workspace = Uuid::new_v4();
        let mut first = WindowAuthority::new(workspace, 11)?;
        let mut second = WindowAuthority::new(workspace, 11)?;
        let request = first.scope();
        assert_ne!(request.0, second.scope().0);
        assert!(first.acknowledge(workspace, second.scope()).is_err());
        assert!(first.acknowledge(Uuid::new_v4(), request).is_err());
        assert_eq!(first.owner, Route::Rust);
        first.acknowledge(workspace, request)?;
        second.acknowledge(workspace, second.scope())?;
        let lease = first.scope();
        let second_lease = second.scope();
        first.disconnect(second_lease);
        second.disconnect(lease);
        assert_eq!(first.owner, Route::Experimental);
        assert_eq!(second.owner, Route::Experimental);
        assert!(first.acknowledge(workspace, request).is_err());
        assert!(first.acknowledge(workspace, lease).is_err());
        assert_eq!(first.owner, Route::Experimental);
        first.disconnect(lease);
        assert_eq!(first.owner, Route::Rust);
        assert!(first.acknowledge(workspace, request).is_err());
        first.acknowledge(workspace, first.scope())?;
        first.disconnect(lease);
        assert_eq!(first.owner, Route::Experimental);
        assert_eq!(second.owner, Route::Experimental);
        assert_eq!(second.scope(), second_lease);
        Ok(())
    }
}
