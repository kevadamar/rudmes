//! Connection & Transaction Resilience State Machine (`P1-19`, `docs/04` §5).
//!
//! **CRITICAL ANTI-CORRUPTION RULE:**
//! If a connection drops while in [`SessionState::InTransaction`], it **MUST**
//! transition to [`SessionState::Broken`] and **MUST NOT** silently reconnect.

use rudmes_core::{AppError, ErrorCode, Result};
use serde::{Deserialize, Serialize};

/// Explicit lifecycle state of a database session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    #[default]
    Disconnected,
    Connecting,
    Ready,
    Executing,
    InTransaction,
    Reconnecting,
    Broken,
}

impl SessionState {
    /// Human-readable label shown in the Services panel and tab badges.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Ready => "Ready",
            Self::Executing => "Executing",
            Self::InTransaction => "In Transaction",
            Self::Reconnecting => "Reconnecting",
            Self::Broken => "Broken (Tx Lost)",
        }
    }
}

/// Pure, testable state machine guarding reconnection & transaction safety.
#[derive(Debug, Clone, Default)]
pub struct SessionStateMachine {
    state: SessionState,
    in_manual_tx: bool,
    last_error: Option<String>,
}

impl SessionStateMachine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SessionState::Disconnected,
            in_manual_tx: false,
            last_error: None,
        }
    }

    #[must_use]
    pub const fn state(&self) -> SessionState {
        self.state
    }

    #[must_use]
    pub const fn is_in_transaction(&self) -> bool {
        self.in_manual_tx
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn begin_connect(&mut self) -> Result<()> {
        if self.state == SessionState::Broken {
            return Err(transaction_broken_error());
        }
        self.state = SessionState::Connecting;
        self.last_error = None;
        Ok(())
    }

    pub fn mark_connected(&mut self) {
        self.state = SessionState::Ready;
        self.in_manual_tx = false;
        self.last_error = None;
    }

    /// Checks whether starting a query is permitted and transitions to `Executing`.
    pub fn begin_execute(&mut self) -> Result<()> {
        match self.state {
            SessionState::Broken => Err(transaction_broken_error()),
            SessionState::Disconnected | SessionState::Reconnecting => Err(AppError::new(
                ErrorCode::Connection,
                "Session is not connected",
            )),
            SessionState::Ready | SessionState::InTransaction => {
                self.state = SessionState::Executing;
                Ok(())
            }
            SessionState::Connecting | SessionState::Executing => Err(AppError::new(
                ErrorCode::Connection,
                "Session is currently busy with another operation",
            )),
        }
    }

    pub fn finish_execute(&mut self) {
        if self.state == SessionState::Executing {
            self.state = if self.in_manual_tx {
                SessionState::InTransaction
            } else {
                SessionState::Ready
            };
        }
    }

    pub fn enter_transaction(&mut self) -> Result<()> {
        if self.state == SessionState::Broken {
            return Err(transaction_broken_error());
        }
        self.in_manual_tx = true;
        self.state = SessionState::InTransaction;
        Ok(())
    }

    pub fn end_transaction(&mut self) {
        self.in_manual_tx = false;
        if self.state == SessionState::InTransaction || self.state == SessionState::Executing {
            self.state = SessionState::Ready;
        }
    }

    /// Handles a transport/network drop.
    ///
    /// Returns `true` **only** when safe to auto-reconnect transparently (idle session).
    /// Returns `false` and locks the session into [`SessionState::Broken`] if a
    /// manual transaction was active!
    pub fn on_connection_lost(&mut self, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        self.last_error = Some(reason);

        if self.in_manual_tx {
            self.state = SessionState::Broken;
            false
        } else {
            self.state = SessionState::Reconnecting;
            true
        }
    }

    /// Explicitly resets a `Broken` session after the user acknowledges the rolled-back tx.
    pub fn acknowledge_reset(&mut self) {
        self.in_manual_tx = false;
        self.state = SessionState::Disconnected;
        self.last_error = None;
    }

    pub fn mark_disconnected(&mut self) {
        self.in_manual_tx = false;
        self.state = SessionState::Disconnected;
    }
}

/// Canonical error emitted when a session drops mid-transaction.
#[must_use]
pub fn transaction_broken_error() -> AppError {
    AppError::new(
        ErrorCode::TransactionBroken,
        "Connection lost — transaction was rolled back by server",
    )
    .with_remediation(
        "Silent auto-reconnect is blocked to protect data integrity. \
         Acknowledge and reset the session before running further statements.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_disconnect_allows_transparent_reconnect() {
        let mut sm = SessionStateMachine::new();
        sm.begin_connect().unwrap();
        sm.mark_connected();
        assert_eq!(sm.state(), SessionState::Ready);

        assert!(sm.on_connection_lost("network timeout"));
        assert_eq!(sm.state(), SessionState::Reconnecting);
    }

    #[test]
    fn disconnect_during_manual_tx_blocks_silent_reconnect() {
        let mut sm = SessionStateMachine::new();
        sm.begin_connect().unwrap();
        sm.mark_connected();
        sm.enter_transaction().unwrap();
        sm.begin_execute().unwrap();

        assert!(!sm.on_connection_lost("SSH tunnel dropped"));
        assert_eq!(sm.state(), SessionState::Broken);

        // Both reconnect and execute must refuse until explicit reset!
        assert_eq!(
            sm.begin_connect().unwrap_err().code,
            ErrorCode::TransactionBroken
        );
        assert_eq!(
            sm.begin_execute().unwrap_err().code,
            ErrorCode::TransactionBroken
        );

        sm.acknowledge_reset();
        assert_eq!(sm.state(), SessionState::Disconnected);
        sm.begin_connect().unwrap();
        sm.mark_connected();
        assert_eq!(sm.state(), SessionState::Ready);
    }
}
