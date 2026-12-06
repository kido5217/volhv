//! Context assembly for LLM turns (openspec/changes/context-turns, D1–D5).
//!
//! The provider request for a turn is assembled fresh at request time from
//! two primitives that already exist: the store's cycle-guarded ancestor
//! walk and the `ChatMessage` provider input type. The assembled list is a
//! query-time artifact — nothing is stored, no new DB read path (design
//! Non-Goals); the immutable log plus the walk is the context mechanism
//! (memory #251).
//!
//! The contract: root-first, oldest→newest, ending with the turn's own
//! prompt (`Prompt`→`user`, `Response`→`assistant` — the enum is
//! exhaustive, so every stored kind maps and nothing can be silently
//! dropped, D2). A walk failure or envelope violation fails the whole
//! turn loudly through one typed error, never a partial context (D3).

use crate::provider::{ChatMessage, ChatRole};
use crate::store::{Block, BlockId, BlockKind, BlockStore, StoreError};
use std::fmt;

/// D4: the cap on block-derived messages, counting the turn's own prompt.
/// A plain const (no settings key — a knob with no config surface is a
/// latent contradiction). The truncation marker is additional and never
/// evicts the final prompt.
pub const MAX_CONTEXT_MESSAGES: usize = 512;

/// Why context assembly refused. One typed error, one outcome: the turn
/// fails loudly (D3) — there is no degraded or partial-context path.
#[derive(Debug)]
pub enum ContextError {
    /// The store walk failed — includes the planted-cycle case
    /// (`StoreError::AncestryCycle`).
    Store(StoreError),
    /// No block row exists for the prompt id itself. Unreachable for a
    /// committed turn; guards the public entry point.
    PromptAbsent(BlockId),
    /// The walked chain ends at a block whose `parent_id` names no
    /// committed row — only FK-disabled surgery plants this (D3), and the
    /// inherited walk would otherwise stop silently with a short context.
    DanglingParent { block: BlockId, parent: BlockId },
    /// A walked block's payload is not the `{"text": …}` envelope the
    /// app writes: invalid JSON, absent `text`, or a non-string `text`.
    /// Decoding runs over the FULL walked path before any truncation, so
    /// envelope validity is a property of the whole chain (D3).
    Payload {
        block: BlockId,
        reason: &'static str,
    },
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => write!(f, "context walk failed: {e}"),
            Self::PromptAbsent(id) => write!(f, "no block {id} to assemble from"),
            Self::DanglingParent { block, parent } => {
                write!(
                    f,
                    "block {block} names parent {parent}, which is not committed"
                )
            }
            Self::Payload { block, reason } => {
                write!(
                    f,
                    "block {block} payload violates the text envelope: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ContextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<StoreError> for ContextError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// Assemble the provider request for the turn whose prompt block is
/// `prompt_id`: the ancestors path from the root to that block, mapped to
/// chat messages in order (root-first, ending with the turn's own prompt),
/// subject to the D4 message cap.
///
/// The store walk is the single primitive; the chain is fully validated
/// (root reached, every envelope decodes) BEFORE truncation, so a request
/// is sent only for a provably complete ancestor path.
pub async fn assemble(
    store: &BlockStore,
    prompt_id: &str,
) -> Result<Vec<ChatMessage>, ContextError> {
    // D1: the existing cycle-guarded walk, nearest-first; reversed into
    // chronological order below.
    let chain = store.ancestors(prompt_id).await?;
    let Some(last) = chain.last() else {
        return Err(ContextError::PromptAbsent(prompt_id.to_string()));
    };
    // D3: `ancestors` stops silently when a parent id names no row (the
    // FK normally forbids that) — a chain that does not end parentless was
    // grafted off the tree and must not ride a short context.
    if let Some(parent) = &last.parent_id {
        return Err(ContextError::DanglingParent {
            block: last.id.clone(),
            parent: parent.clone(),
        });
    }
    // D3: envelope decode over the FULL walked path BEFORE truncation.
    let mut messages = Vec::with_capacity(chain.len());
    for block in chain.iter().rev() {
        messages.push(to_message(block)?);
    }
    // D4: keep the NEAREST `MAX_CONTEXT_MESSAGES` blocks (counting the
    // final prompt); drop the oldest; prefix exactly one marker naming how
    // many were dropped. The marker is additional — it never evicts the
    // prompt, and no chain at or under the cap is touched.
    if messages.len() > MAX_CONTEXT_MESSAGES {
        let dropped = messages.len() - MAX_CONTEXT_MESSAGES;
        let kept = messages.split_off(dropped);
        let mut out = Vec::with_capacity(kept.len() + 1);
        out.push(ChatMessage {
            role: ChatRole::System,
            content: format!("Earlier context omitted: {dropped} blocks (context truncated)."),
        });
        out.extend(kept);
        return Ok(out);
    }
    Ok(messages)
}

fn to_message(block: &Block) -> Result<ChatMessage, ContextError> {
    let value: serde_json::Value =
        serde_json::from_str(&block.payload).map_err(|_| ContextError::Payload {
            block: block.id.clone(),
            reason: "payload is not valid JSON",
        })?;
    let text = value
        .get("text")
        .and_then(|t| t.as_str())
        .ok_or_else(|| ContextError::Payload {
            block: block.id.clone(),
            reason: "payload carries no text string",
        })?;
    // D2: exhaustive match over the kind enum — every stored kind maps
    // (a new kind is a compile error here, never a silently-dropped block).
    let role = match block.kind {
        BlockKind::Prompt => ChatRole::User,
        BlockKind::Response => ChatRole::Assistant,
    };
    Ok(ChatMessage {
        role,
        content: text.to_string(),
    })
}
