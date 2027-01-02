//! The sessions feature: sessions, transcripts, timelines, trees and search. Its logic and SQL
//! live here; the server serves its endpoints.

mod activity;
mod cursor;
mod facts;
mod find;
mod first_prompt;
mod list;
mod request;
mod search;
mod slow;
mod timeline;
mod tool_content;
mod tool_filter;
mod transcript;
mod tree;
mod turn_cost;

pub use activity::{
    ActivityFilter, ActivitySessionRow, ActivityStepKind, ActivityStepsRow, RetryRow,
    STEP_BATCH_MAX, activity_retries, activity_sessions, activity_steps,
};
pub use cursor::{Cursor, RootCursor};
pub use facts::{
    BillingRow, NormalizerVersionRow, SESSION_FACTS_READS, SessionTitleRow, StoredArtifact,
    StoredSessionRow, normalizer_versions, session_billing, session_facts_insert_sql,
    stale_session_facts_sql, stored_sessions, stored_title, stored_tree,
};
pub use find::{ExportSessionRow, named_sessions};
pub use first_prompt::{FirstPromptRow, first_prompts};
pub use list::{
    FacetCount, FacetRow, ForeignPageTokenError, Origin, RUNNING_WINDOW_MINUTES, RootFacets,
    RootFilter, RootOrder, RootPage, RootRow, RootSort, RootSortKey, SortDirection, count_facets,
    root_facets, root_page,
};
pub use request::{
    AttemptRow, CallAttemptRow, CallRequest, PartsRead, RequestEntry, RequestHashes, RequestItem,
    RequestMessage, RequestPartRow, RequestParts, RequestSettingsRow, RequestShape, RequestSources,
    RunLineRow, Runs, SessionNativeIdRow, UnlinkedTurnRow, UnresolvedReason,
};
pub use search::{HitRow, search_messages};
pub use slow::{SlowTagRow, slow_tags};
pub use timeline::{CallCostRow, ShellStageRow, StepFacts, StepRow, call_costs, step_page};
pub use tool_content::{
    TOOL_CONTENT_MAX_BYTES, ToolCallParentRow, ToolContentRow, ToolContentStageRow,
    tool_call_parent, tool_content,
};
pub use tool_filter::{InvalidToolFilter, ToolFilter};
pub use transcript::{
    ContentBlock, MessageContent, MessageRow, PageTools, ParseThreadCursorError, ThreadCursor,
    ToolCallIdRow, ToolResultContent, ToolResultRow, TranscriptExtentRow, TranscriptPage,
    TranscriptRead, tool_call_ids, transcript_extent,
};
pub use tree::{
    NamedSessionRow, ReportedCost, SessionTrees, TreeMemberRow, TreeRollup, session_exists,
    session_roots, sessions_named,
};
pub use turn_cost::{
    AssociationEvidence, ChildAssociation, CostScope, CostSessionRow, EdgeSessionRow, EdgeSessions,
    TurnAllocation, TurnCostCoverageRow, TurnCostGroup, TurnCostOrigin, TurnCostRow,
    UnattributedReason, UnreadBoundaryError, launch_turns, turn_cost_associations,
    turn_cost_coverage, turn_cost_edge_sessions, turn_cost_groups, turn_cost_launches,
    turn_cost_sessions, turn_costs,
};
