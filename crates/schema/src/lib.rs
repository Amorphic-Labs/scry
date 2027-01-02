//! Canonical entities, data classes and validated identifiers shared by every scry crate.
//!
//! Row types are plain serde types; `scry-store` moves them in and out of ClickHouse, so no
//! crate that depends on this one compiles a database driver.

#[macro_use]
mod macros;

mod call_line;

mod class;
mod entity;
mod event_id;
mod harness;
mod inbox;
mod migration;
mod name;
mod person;
mod raw;
mod session_fact;
mod session_state;
mod session_step;
mod slow_threshold;
mod subject;
mod tenant;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod trace;

pub use call_line::{CALL_LINE_COLUMNS, CALL_LINE_TABLE};
pub use class::{Column, DataClass, SECRET_PREFIX};
pub use entity::{
    ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE, ANTIGRAVITY_TITLE_EVENT_KIND,
    ANTIGRAVITY_WORKSPACE_EVENT_KIND, ARTIFACT_ROLE_ATTRIBUTE, AgentType, AntigravityGenerationRow,
    ApiErrorCode, ArgumentsDigest, Artifact, ArtifactColumns, ArtifactKind, ArtifactRole,
    ArtifactRow, AuthMode, BashCommandClass, BatchEntry, CLAUDE_CODE_ATTACHMENT_TYPE,
    CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE, CLAUDE_CODE_RETRY_LINKER, CLAUDE_CODE_RUN_HASH_LINKER,
    CLAUDE_CODE_SESSION_TOKENS_METRIC, CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE,
    CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE, CLAUDE_CODE_WAIT_LINKER,
    CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, CODEX_SPAN_LINKER, CODEX_TIER_LINKER, CODEX_WAIT_LINKER,
    CallCopyKind, CallCopyRow, CallOrigin, CaptureSetting, ClaudeCodeApiRequestRow,
    ClaudeCodeAttribution, ClaudeCodeHookEventRunRow, ClaudeCodeLlmCallEndRow,
    ClaudeCodeLlmCallIterationRow, ClaudeCodeModelFallbackRow, ClaudeCodeRequestPartKind,
    ClaudeCodeRequestPartRow, ClaudeCodeSpanKind, ClaudeCodeSpanRow, ClaudeCodeToolHookEvent,
    ClaudeCodeToolHookRow, CodexCellId, CodexCellRole, CodexLlmCallSpanRow, CodexPlanType,
    CodexSpanKind, CodexToolCallCellRow, CodexToolCallItemRow, CodexToolHookRow, CodexTurnCostRow,
    CompactionRow, CompactionTrigger, ContentClaudeCodeRequestPartRow, ContentClaudeCodeRequestRow,
    ContentErrorRow, ContentExtraFieldRow, ContentMessageRow, ContentMut, ContentToolIoRow,
    ContentToolResultRow, CoreRow, CoreTable, CountedIn, DecisionSource, EdgeKind, Entrypoint,
    ErrorClass, ErrorFingerprint, ErrorRow, FallibleRow, FastModeState, GIT_BRANCH_EVENT_KIND,
    GIT_REPOSITORY_URL_EVENT_KIND, HashKind, HookEvent, HookRunRow, HostPath, HostRow,
    InferenceGeo, InvalidArtifactError, InvalidLinkRowError, InvalidMetricPointError,
    InvalidRequestBaseError, Link, LinkBatch, LinkRow, LlmCallOtelRow, LlmCallRow, MarkKind,
    MessageRole, MessageRow, MetricPoint, MetricPointColumns, ModelFallbackScope, MonitorRunRow,
    OtelMetricName, OtelPrompt, PR_CREATE_STAGE, PermissionDecision, PipelineRangeRow, PointValue,
    PromptText, Provider, QuotaSampleRow, QuotaSource, QuotaWindow, RangeCountKey, ReadStats,
    ReasoningEffort, Relation, RequestBase, RowHeader, STORED_RESULT, ScryMetricRow, ServiceTier,
    SessionBillingRow, SessionBlockRow, SessionColumn, SessionEndRow, SessionEventKind,
    SessionEventRow, SessionHookRow, SessionMetricRow, SessionOrchestratorRow, SessionRow,
    SessionTokenType, ShellParseStatus, ShellStage, SkillName, Speed, StepHeader, StepStatus,
    StoredResult, TITLE_EVENT_KINDS, TableRows, Temporality, TokenBuckets, TokenCheck,
    ToolCallDecisionRow, ToolCallEndRow, ToolCallOtelRow, ToolCallRow, ToolCallShellRow,
    ToolCategory, ToolKind, ToolName, TraceParentSource, TurnEndRow, TurnRow, TurnStarter,
    USAGE_SOURCE_ATTRIBUTE, UncountedReason, UncountedRecordRow, Unit, UnitKind, UsageSource,
    WaitEndRow, WaitKind, WaitRow, Withheld,
};
pub use event_id::{
    AnyEntity, ClaudeCodeApiRequestId, Entity, EventId, InvalidHexIdError, InvalidSha256HashError,
    LlmCallId, Owner, RecordDigest, SessionId, Sha256Hash, TurnId, UnitDigest,
};
pub use harness::{HarnessKind, OtherHarness};
pub use inbox::{
    InboxEpisodeId, InboxFingerprint, InboxItem, InboxProducer, InvalidInboxFingerprintError,
};
pub use migration::{Migration, MigrationSet};
pub use name::{
    AttributeKey, ExtId, HarnessVersion, HookId, InvalidNameError, LinkerId, MetricId, ModelId,
    NativeId, NormalizerId, RecordKind, StreamName, UnknownNameError,
};
pub use person::{EmptyPersonError, IdentityKind, PEOPLE_COLUMNS, PEOPLE_TABLE, Person, PersonId};
pub use raw::{RawRef, RawTable};
pub use session_fact::{
    SESSION_FACT_COLUMNS, SESSION_FACT_TABLE, SESSION_FACTS_CONSUMER, SESSION_FACTS_VERSION,
};
pub use session_state::{
    OwnWork, OwnWorkKind, SessionOutcome, SessionState, StateIcon, StateTone, StateWords,
};
pub use session_step::{SESSION_STEP_COLUMNS, SESSION_STEP_TABLE};
pub use slow_threshold::{SLOW_THRESHOLD_COLUMNS, SLOW_THRESHOLD_TABLE};
pub use subject::{InvalidSubjectRefError, SubjectKind, SubjectRef};
pub use tenant::{HostId, HostName, InvalidHostNameError, InvalidUuidError, TenantId};
pub use trace::{SpanId, TraceId};
