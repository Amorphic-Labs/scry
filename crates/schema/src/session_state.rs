//! Session outcomes and the state shown to a person.

use crate::SessionId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

string_enum! {
    /// How the last turn ended according to the stored records.
    pub enum SessionOutcome {
        /// The turn completed.
        Finished => "finished",
        /// The turn failed.
        Failed => "failed",
        /// The turn was interrupted.
        Cancelled => "cancelled",
        /// Quota exhausted.
        Limited => "hit_limit",
        /// The turn has no end.
        Unfinished => "stopped",
        /// No recorded turn.
        Unknown => "unknown",
    }
}

string_enum! {
    /// What the harness is waiting for.
    #[derive(utoipa::ToSchema)]
    #[schema(rename_all = "snake_case")]
    pub enum OwnWorkKind {
        /// Background command.
        Command => "command",
        /// Monitor task.
        Monitor => "monitor",
        /// Child session.
        Subagent => "subagent",
        /// Workflow run.
        Workflow => "workflow",
        /// Scheduled wake-up.
        WakeUp => "wake_up",
    }
}

/// One task that can restart the agent loop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OwnWork {
    /// The source of the next turn.
    pub kind: OwnWorkKind,
    /// A description when the harness provides one.
    #[schema(value_type = Option<String>, required = true)]
    pub name: Option<Box<str>>,
    /// When the task began.
    pub since: DateTime<Utc>,
}

/// What a session is doing, or how it was left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionState {
    /// Needs approval.
    NeedsApproval {
        /// When this state began.
        since: DateTime<Utc>,
        /// The descendant waiting on a person, if any.
        #[schema(value_type = Option<String>, required = true)]
        in_subagent: Option<SessionId>,
    },
    /// Asked a question.
    AskedQuestion {
        /// When this state began.
        since: DateTime<Utc>,
        /// The descendant waiting on a person, if any.
        #[schema(value_type = Option<String>, required = true)]
        in_subagent: Option<SessionId>,
    },
    /// Hit a limit.
    HitLimit {
        /// When this state began.
        since: DateTime<Utc>,
        /// When the quota resets, if known.
        #[schema(required = true)]
        resets_at: Option<DateTime<Utc>>,
        /// When the harness expects to resume on its own.
        #[schema(required = true)]
        continues_at: Option<DateTime<Utc>>,
    },
    /// Went on without your answer.
    WentOn {
        /// When this state began.
        since: DateTime<Utc>,
    },
    /// Failed.
    Failed {
        /// When this state began.
        since: DateTime<Utc>,
    },
    /// Cancelled.
    Cancelled {
        /// When this state began.
        since: DateTime<Utc>,
    },
    /// Stopped without finishing.
    Stopped {
        /// When this state began.
        since: DateTime<Utc>,
    },
    /// Working.
    Working {
        /// When this state began.
        since: DateTime<Utc>,
        /// Whether a reader or hook can report approval prompts.
        can_see_approvals: bool,
    },
    /// Waiting for its own work.
    OwnWork {
        /// When this state began.
        since: DateTime<Utc>,
        /// The oldest outstanding task.
        work: OwnWork,
        /// Additional outstanding tasks.
        more: u32,
    },
    /// Finished.
    Finished {
        /// When this state began.
        since: DateTime<Utc>,
    },
    /// No end recorded.
    Unknown,
}

string_enum! {
    /// Symbol paired with a state label.
    #[derive(utoipa::ToSchema)]
    #[schema(rename_all = "snake_case")]
    pub enum StateIcon {
        /// Hand.
        Hand => "hand",
        /// Question.
        Question => "question",
        /// Gauge.
        Gauge => "gauge",
        /// Forward.
        Forward => "forward",
        /// Cross.
        Cross => "cross",
        /// Ban.
        Ban => "ban",
        /// Stop.
        Stop => "stop",
        /// Live dot.
        LiveDot => "live_dot",
        /// Hourglass.
        Hourglass => "hourglass",
        /// Check.
        Check => "check",
        /// Dashed circle.
        DashedCircle => "dashed_circle",
    }
}
string_enum! {
    /// How prominently to show the state.
    #[derive(utoipa::ToSchema)]
    #[schema(rename_all = "snake_case")]
    pub enum StateTone {
        /// Waiting for a person.
        YourTurn => "your_turn",
        /// May continue by itself.
        Running => "running",
        /// The turn failed.
        Failed => "failed",
        /// No more work expected.
        Over => "over",
    }
}

/// The full and compact presentations share a symbol and tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateWords {
    /// Full label. Append the local time when the session resumes automatically.
    pub label: &'static str,
    /// Compact label for narrow rows.
    pub short: &'static str,
    /// Symbol beside the label.
    pub icon: StateIcon,
    /// Emphasis for the label.
    pub tone: StateTone,
}

impl SessionState {
    /// The presentation shared by all views of this session.
    pub const fn words(&self) -> StateWords {
        let (label, short, icon, tone) = match self {
            Self::HitLimit {
                continues_at: Some(_),
                ..
            } => (
                "Continues at",
                "Limit",
                StateIcon::Gauge,
                StateTone::Running,
            ),
            Self::NeedsApproval { .. } => (
                "Needs approval",
                "Approval",
                StateIcon::Hand,
                StateTone::YourTurn,
            ),
            Self::AskedQuestion { .. } => (
                "Asked a question",
                "Question",
                StateIcon::Question,
                StateTone::YourTurn,
            ),
            Self::HitLimit { .. } => (
                "Hit a limit",
                "Limit",
                StateIcon::Gauge,
                StateTone::YourTurn,
            ),
            Self::WentOn { .. } => (
                "Went on without your answer",
                "Went on",
                StateIcon::Forward,
                StateTone::YourTurn,
            ),
            Self::Failed { .. } => ("Failed", "Failed", StateIcon::Cross, StateTone::Failed),
            Self::Cancelled { .. } => ("Cancelled", "Cancelled", StateIcon::Ban, StateTone::Over),
            Self::Stopped { .. } => (
                "Stopped without finishing",
                "Stopped",
                StateIcon::Stop,
                StateTone::Over,
            ),
            Self::Working { .. } => ("Working", "Working", StateIcon::LiveDot, StateTone::Running),
            Self::OwnWork { .. } => (
                "Waiting for its own work",
                "Own work",
                StateIcon::Hourglass,
                StateTone::Running,
            ),
            Self::Finished { .. } => ("Finished", "Finished", StateIcon::Check, StateTone::Over),
            Self::Unknown => (
                "No end recorded",
                "–",
                StateIcon::DashedCircle,
                StateTone::Over,
            ),
        };
        StateWords {
            label,
            short,
            icon,
            tone,
        }
    }

    /// When the session entered this state; `None` when no end is recorded.
    pub const fn since(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::NeedsApproval { since, .. }
            | Self::AskedQuestion { since, .. }
            | Self::HitLimit { since, .. }
            | Self::WentOn { since }
            | Self::Failed { since }
            | Self::Cancelled { since }
            | Self::Stopped { since }
            | Self::Working { since, .. }
            | Self::OwnWork { since, .. }
            | Self::Finished { since } => Some(*since),
            Self::Unknown => None,
        }
    }

    /// Whether a person has an outstanding decision or missed a question.
    pub const fn needs_person(&self) -> bool {
        matches!(self.words().tone, StateTone::YourTurn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_continuation_needs_no_person() {
        let since = DateTime::UNIX_EPOCH;
        for continues_at in [None, Some(since)] {
            let state = SessionState::HitLimit {
                since,
                resets_at: Some(since),
                continues_at,
            };
            assert_eq!(state.needs_person(), continues_at.is_none());
            assert_eq!(
                serde_json::to_value(&state).unwrap()["kind"],
                SessionOutcome::Limited.as_str()
            );
            assert_eq!(
                state.words().label,
                if continues_at.is_some() {
                    "Continues at"
                } else {
                    "Hit a limit"
                }
            );
        }
    }
}
