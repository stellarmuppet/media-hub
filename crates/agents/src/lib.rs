//! Agent bridge boundary (M0 stub; companion session, OpenCode adapter and
//! announcements land in M5).

/// State of an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Working,
    WaitingInput,
    Done,
    Failed,
}

/// Event vocabulary every adapter translates into (design §2.6, §3.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEventKind {
    Submitted,
    Progress,
    NeedsInput,
    Completed,
    Failed,
}

/// A long-running work session (companion chat or external agent adapter).
pub trait AgentSession: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;
    fn state(&self) -> AgentState;
}
