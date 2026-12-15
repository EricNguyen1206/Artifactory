use anyhow::{Context as _, Result, ensure};

use crate::{channel::Scope, registry::Route};

pub(crate) fn transfer(current: u64, checkpoint: u64, ack: Option<u64>) -> Option<u64> {
    if ack != Some(checkpoint) {
        return None;
    }
    current.checked_add(1)
}

pub(crate) struct WindowAuthority {
    scope: Scope,
    owner: Route,
}

impl WindowAuthority {
    pub(crate) fn new(workspace: u64, checkpoint: u64) -> Self {
        Self {
            scope: (workspace, 1, checkpoint),
            owner: Route::Rust,
        }
    }

    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }

    pub(crate) fn acknowledge(&mut self, (workspace, generation, checkpoint): Scope) -> Result<()> {
        let (expected_workspace, current, expected_checkpoint) = self.scope;
        ensure!(
            workspace == expected_workspace && generation == current && self.owner == Route::Rust,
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
        let mut first = WindowAuthority::new(7, 11);
        let mut second = WindowAuthority::new(7, 12);
        let request = first.scope();
        assert!(first.acknowledge(second.scope()).is_err());
        assert!(first.acknowledge((8, 1, 11)).is_err());
        assert_eq!(first.owner, Route::Rust);
        first.acknowledge(request)?;
        second.acknowledge(second.scope())?;
        let lease = first.scope();
        assert!(first.acknowledge(request).is_err());
        assert!(first.acknowledge(lease).is_err());
        assert_eq!(first.owner, Route::Experimental);
        first.disconnect(lease);
        assert_eq!(first.owner, Route::Rust);
        assert!(first.acknowledge(request).is_err());
        first.acknowledge(first.scope())?;
        first.disconnect(lease);
        assert_eq!(first.owner, Route::Experimental);
        assert_eq!(second.owner, Route::Experimental);
        assert_eq!(second.scope(), (7, 2, 12));
        Ok(())
    }
}
