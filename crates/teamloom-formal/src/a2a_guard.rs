//! Formally verified Hybrid-A2A-Queue Envelope Guards, Seat-Addressed Settlement,
//! Idempotency, Visibility Leases, Attachment Immutability, and Path Confinement.
//!
//! Covers safety property `T9` and conformance obligations `C8..C15`, `N1`, `N5..N8`, `I2`, and `I12`.
//! Every exported function has a **total** input domain (`requires`-free).

#![allow(clippy::manual_range_contains)]

use crate::circuit::ActorRole;
use vstd::prelude::*;

verus! {

/// Envelope message statuses in the Duplex Hybrid-A2A-Queue.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum MessageStatus {
    Queued,
    Delivered,
    Acked,
}

/// Canonical A2A envelope kinds (`Result` settles a `Dispatch`; `Ack`/`Progress` never do).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum A2aMessageKind {
    Dispatch,
    Question,
    Critique,
    Decision,
    Result,
    Progress,
    Ack,
    Handoff,
}

///Immutable envelope destination (`N5` vs `N1`: role-seat addressing lets settlement follow
/// seat handoffs without rewriting the envelope or breaking `envelope_sha256`!).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum EnvelopeTarget {
    DirectTeam(u32),
    RoleSeat(ActorRole),
}

/// Outcomes of sender-scoped idempotency resolution (`C9a`, `C9b`, `I2`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum IdempotencyOutcome {
    FreshInsert,
    DeduplicatedExisting,
    ConflictPayloadMismatch,
}

/// Spec predicate: byte is lowercase ASCII hex (`0-9` or `a-f`).
pub open spec fn is_lower_hex_spec(b: u8) -> bool {
    (b >= 48 && b <= 57) || (b >= 97 && b <= 102)
}

/// Spec predicate: slice is an exact 40-character lowercase hexadecimal Git SHA (`N8`).
pub open spec fn is_valid_git_oid_spec(bytes: Seq<u8>) -> bool {
    bytes.len() == 40 && forall|i: int| 0 <= i < 40 ==> is_lower_hex_spec(#[trigger] bytes[i])
}

/// Verified check that `bytes` is a 40-character lowercase hexadecimal Git commit/tree OID (`N8`).
pub fn is_valid_git_oid_bytes(bytes: &[u8]) -> (ok: bool)
    ensures
        ok == is_valid_git_oid_spec(bytes@),
{
    if bytes.len() != 40 {
        return false;
    }
    let mut i: usize = 0;
    while i < 40
        invariant
            0 <= i <= 40,
            bytes.len() == 40,
            forall|j: int| 0 <= j < i ==> is_lower_hex_spec(#[trigger] bytes@[j]),
        decreases 40 - i,
    {
        let b = bytes[i];
        let hex = (b >= 48 && b <= 57) || (b >= 97 && b <= 102);
        if !hex {
            return false;
        }
        i += 1;
    }
    true
}

/// Spec predicate: ASCII alphanumeric byte `[A-Za-z0-9]`.
pub open spec fn is_ascii_alnum_spec(b: u8) -> bool {
    (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || (b >= 48 && b <= 57)
}

/// Spec predicate: safe identifier continuation byte `[A-Za-z0-9._:-]`.
pub open spec fn is_ident_byte_spec(b: u8) -> bool {
    is_ascii_alnum_spec(b)
        || b == 46 // '.'
        || b == 95 // '_'
        || b == 58 // ':'
        || b == 45 // '-'
}

/// Spec predicate: valid bounded identifier `^[A-Za-z0-9][A-Za-z0-9._:-]{0,99}$` with no `..` (`C14`).
/// Requiring an alphanumeric first character strictly rejects CLI flag injection (`--some-flag`, `-rf`)
/// and dotfile traversal (`..`, `.hidden`).
pub open spec fn is_valid_identifier_spec(bytes: Seq<u8>) -> bool {
    1 <= bytes.len() <= 100
        && is_ascii_alnum_spec(bytes[0])
        && (forall|i: int| 0 <= i < bytes.len() ==> is_ident_byte_spec(#[trigger] bytes[i]))
        && (forall|i: int|
            #![trigger bytes[i]]
            0 <= i < bytes.len() - 1 ==> !(bytes[i] == 46 && bytes[i + 1] == 46))
}

/// Verified identifier validator preventing command/flag/paste injection in terminal wakes (`C14`).
pub fn is_valid_identifier_bytes(bytes: &[u8]) -> (ok: bool)
    ensures
        ok == is_valid_identifier_spec(bytes@),
{
    let n = bytes.len();
    if n == 0 || n > 100 {
        return false;
    }
    let b0 = bytes[0];
    let first_alnum = (b0 >= 65 && b0 <= 90) || (b0 >= 97 && b0 <= 122) || (b0 >= 48 && b0 <= 57);
    if !first_alnum {
        return false;
    }
    let mut i: usize = 0;
    while i < n
        invariant
            0 <= i <= n,
            n == bytes.len(),
            1 <= n <= 100,
            is_ascii_alnum_spec(bytes@[0]),
            forall|j: int| 0 <= j < i ==> is_ident_byte_spec(#[trigger] bytes@[j]),
            forall|j: int|
                #![trigger bytes@[j]]
                0 <= j < i - 1 ==> !(bytes@[j] == 46 && bytes@[j + 1] == 46),
        decreases n - i,
    {
        let b = bytes[i];
        let good = (b >= 65 && b <= 90)
            || (b >= 97 && b <= 122)
            || (b >= 48 && b <= 57)
            || b == 46
            || b == 95
            || b == 58
            || b == 45;
        if !good {
            return false;
        }
        if i > 0 && bytes[i - 1] == 46 && b == 46 {
            return false;
        }
        i += 1;
    }
    true
}

/// Spec predicate: Unicode scalar value is an ASCII/C1 control or bidi/zero-width spoof character (`N7`).
pub open spec fn is_control_or_bidi_spec(cp: u32) -> bool {
    cp <= 0x1F
        || (cp >= 0x7F && cp <= 0x9F)
        || cp == 0x061C
        || cp == 0x200B
        || (cp >= 0x200E && cp <= 0x200F)
        || (cp >= 0x2028 && cp <= 0x202E)
        || cp == 0x2060
        || (cp >= 0x2066 && cp <= 0x206F)
        || cp == 0xFEFF
}

/// Verified check rejecting terminal control, bracketed-paste escape, CR/LF, and bidi characters (`N7`).
pub fn has_control_or_bidi_codepoints(cps: &[u32]) -> (bad: bool)
    ensures
        bad == exists|i: int| 0 <= i < cps@.len() && is_control_or_bidi_spec(#[trigger] cps@[i]),
{
    let mut i: usize = 0;
    while i < cps.len()
        invariant
            0 <= i <= cps.len(),
            forall|j: int| 0 <= j < i ==> !is_control_or_bidi_spec(#[trigger] cps@[j]),
        decreases cps.len() - i,
    {
        let cp = cps[i];
        let hit = cp <= 0x1F
            || (cp >= 0x7F && cp <= 0x9F)
            || cp == 0x061C
            || cp == 0x200B
            || (cp >= 0x200E && cp <= 0x200F)
            || (cp >= 0x2028 && cp <= 0x202E)
            || cp == 0x2060
            || (cp >= 0x2066 && cp <= 0x206F)
            || cp == 0xFEFF;
        if hit {
            return true;
        }
        i += 1;
    }
    false
}

/// Spec predicate: Unicode scalar value falls in CJK/Kana/Hangul blocks (blocked in autonomous A2A mode).
pub open spec fn is_cjk_codepoint_spec(cp: u32) -> bool {
    (cp >= 0x3040 && cp <= 0x30FF)
        || (cp >= 0x3400 && cp <= 0x4DBF)
        || (cp >= 0x4E00 && cp <= 0x9FFF)
        || (cp >= 0xF900 && cp <= 0xFAFF)
        || (cp >= 0xAC00 && cp <= 0xD7AF)
}

/// Verified English-only autonomous A2A CJK detector.
pub fn has_cjk_codepoints(cps: &[u32]) -> (has_cjk: bool)
    ensures
        has_cjk == exists|i: int| 0 <= i < cps@.len() && is_cjk_codepoint_spec(#[trigger] cps@[i]),
{
    let mut i: usize = 0;
    while i < cps.len()
        invariant
            0 <= i <= cps.len(),
            forall|j: int| 0 <= j < i ==> !is_cjk_codepoint_spec(#[trigger] cps@[j]),
        decreases cps.len() - i,
    {
        let cp = cps[i];
        let hit = (cp >= 0x3040 && cp <= 0x30FF)
            || (cp >= 0x3400 && cp <= 0x4DBF)
            || (cp >= 0x4E00 && cp <= 0x9FFF)
            || (cp >= 0xF900 && cp <= 0xFAFF)
            || (cp >= 0xAC00 && cp <= 0xD7AF);
        if hit {
            return true;
        }
        i += 1;
    }
    false
}

/// Spec predicate: safe path character `[A-Za-z0-9_./-]`.
pub open spec fn is_path_byte_spec(b: u8) -> bool {
    is_ascii_alnum_spec(b)
        || b == 46 // '.'
        || b == 95 // '_'
        || b == 47 // '/'
        || b == 45 // '-'
}

/// Verified shared-workspace relative path confinement check:
/// non-empty, <= 240 bytes, alphanumeric first byte, no trailing `/`, no `//`, and no `..`.
pub fn is_safe_shared_rel_path(bytes: &[u8]) -> (ok: bool)
    ensures
        ok ==> (
            1 <= bytes@.len() <= 240
            && is_ascii_alnum_spec(bytes@[0])
            && bytes@[bytes@.len() - 1] != 47
            && (forall|i: int| 0 <= i < bytes@.len() ==> is_path_byte_spec(#[trigger] bytes@[i]))
            && (forall|i: int|
                #![trigger bytes@[i]]
                0 <= i < bytes@.len() - 1 ==> !(bytes@[i] == 46 && bytes@[i + 1] == 46))
            && (forall|i: int|
                #![trigger bytes@[i]]
                0 <= i < bytes@.len() - 1 ==> !(bytes@[i] == 47 && bytes@[i + 1] == 47))
        ),
{
    let n = bytes.len();
    if n == 0 || n > 240 {
        return false;
    }
    let b0 = bytes[0];
    let first_alnum = (b0 >= 65 && b0 <= 90) || (b0 >= 97 && b0 <= 122) || (b0 >= 48 && b0 <= 57);
    if !first_alnum || bytes[n - 1] == 47 {
        return false;
    }
    let mut i: usize = 0;
    while i < n
        invariant
            0 <= i <= n,
            n == bytes.len(),
            1 <= n <= 240,
            is_ascii_alnum_spec(bytes@[0]),
            bytes@[n - 1] != 47,
            forall|j: int| 0 <= j < i ==> is_path_byte_spec(#[trigger] bytes@[j]),
            forall|j: int|
                #![trigger bytes@[j]]
                0 <= j < i - 1 ==> !(bytes@[j] == 46 && bytes@[j + 1] == 46),
            forall|j: int|
                #![trigger bytes@[j]]
                0 <= j < i - 1 ==> !(bytes@[j] == 47 && bytes@[j + 1] == 47),
        decreases n - i,
    {
        let b = bytes[i];
        let good = (b >= 65 && b <= 90)
            || (b >= 97 && b <= 122)
            || (b >= 48 && b <= 57)
            || b == 46
            || b == 95
            || b == 47
            || b == 45;
        if !good {
            return false;
        }
        if i > 0 {
            if bytes[i - 1] == 46 && b == 46 {
                return false;
            }
            if bytes[i - 1] == 47 && b == 47 {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// Verified attachment immutability check (`C15`): refuses reading or attaching a shared artifact
/// whose live SHA-256 digest differs from the envelope's declared `expected_sha256_id`.
pub fn verify_attachment_digest(
    expected_sha256_id: u64,
    observed_sha256_id: u64,
) -> (ok: bool)
    ensures
        ok == (expected_sha256_id != 0 && expected_sha256_id == observed_sha256_id),
{
    expected_sha256_id != 0 && expected_sha256_id == observed_sha256_id
}

/// Verified sender-scoped idempotency resolution (`C9a`, `C9b`, `I2`).
pub fn resolve_idempotency(
    existing_payload_hash_for_sender: Option<u64>,
    new_payload_hash: u64,
) -> (out: IdempotencyOutcome)
    ensures
        existing_payload_hash_for_sender is None ==> out == IdempotencyOutcome::FreshInsert,
        existing_payload_hash_for_sender == Some(new_payload_hash)
            ==> out == IdempotencyOutcome::DeduplicatedExisting,
        (existing_payload_hash_for_sender is Some
            && existing_payload_hash_for_sender->Some_0 != new_payload_hash)
            ==> out == IdempotencyOutcome::ConflictPayloadMismatch,
{
    match existing_payload_hash_for_sender {
        None => IdempotencyOutcome::FreshInsert,
        Some(h) => {
            if h == new_payload_hash {
                IdempotencyOutcome::DeduplicatedExisting
            } else {
                IdempotencyOutcome::ConflictPayloadMismatch
            }
        }
    }
}

/// Verified unread visibility predicate (`C10` TTL expiry + `C12` crash-safe visibility lease + `C13` retryable wake).
pub fn is_visible_in_unread_inbox(
    status: MessageStatus,
    durably_settled: bool,
    expires_ms: u64,
    lease_until_ms: Option<u64>,
    now_ms: u64,
) -> (visible: bool)
    ensures
        now_ms >= expires_ms ==> !visible,
        durably_settled ==> !visible,
        (now_ms < expires_ms
            && !durably_settled
            && lease_until_ms is Some
            && now_ms >= lease_until_ms->Some_0)
            ==> visible,
{
    if now_ms >= expires_ms || durably_settled {
        return false;
    }
    match lease_until_ms {
        Some(until) => now_ms >= until,
        None => status == MessageStatus::Queued || status == MessageStatus::Delivered,
    }
}

/// Spec predicate: actor currently holds settlement authority for `target` (`N1` + `N5` harmonized:
/// role-seat addressing lets the new active `PmHeader`/`PmPair` settle seat mail after handoff
/// without mutating the envelope or invalidating `envelope_sha256`!).
pub open spec fn is_authorized_envelope_settler_spec(
    target: EnvelopeTarget,
    actor_team: u32,
    actor_role: ActorRole,
    actor_is_active_role_holder: bool,
) -> bool {
    match target {
        EnvelopeTarget::DirectTeam(dest_team) => actor_team == dest_team,
        EnvelopeTarget::RoleSeat(dest_role) => {
            actor_role == dest_role && actor_is_active_role_holder
        }
    }
}

/// Spec predicate: reply kind constitutes a substantive completion/answer for `parent_kind` (`I12`).
/// - A `Dispatch` is settled ONLY by `Result` or `Decision` (never `Ack` or `Progress`!).
/// - Other requests are answered by `Result`, `Decision`, or `Critique` (never `Ack` or `Progress`!).
pub open spec fn is_substantive_reply_for_parent_spec(
    parent_kind: A2aMessageKind,
    reply_kind: A2aMessageKind,
) -> bool {
    match parent_kind {
        A2aMessageKind::Dispatch => {
            reply_kind == A2aMessageKind::Result || reply_kind == A2aMessageKind::Decision
        }
        _ => {
            reply_kind == A2aMessageKind::Result
                || reply_kind == A2aMessageKind::Decision
                || reply_kind == A2aMessageKind::Critique
        }
    }
}

/// Verified reply-settlement evaluation (`T9`, `N1`, `N5`, `I12`):
/// Returns `(settles_parent_unread, counts_as_substantive_answer)`:
/// - Only the authorized target (direct addressee or active holder of the target `RoleSeat`) can settle!
/// - For `Dispatch`, an `Ack` or `Progress` message neither counts as an answer NOR settles the dispatch!
pub fn evaluate_reply_settlement(
    target: EnvelopeTarget,
    parent_kind: A2aMessageKind,
    actor_team: u32,
    actor_role: ActorRole,
    actor_is_active_role_holder: bool,
    reply_kind: A2aMessageKind,
) -> (rel: (bool, bool))
    ensures
        !is_authorized_envelope_settler_spec(
            target,
            actor_team,
            actor_role,
            actor_is_active_role_holder,
        ) ==> (!rel.0 && !rel.1),
        (reply_kind == A2aMessageKind::Ack || reply_kind == A2aMessageKind::Progress)
            ==> !rel.1,
        (parent_kind == A2aMessageKind::Dispatch
            && (reply_kind == A2aMessageKind::Ack || reply_kind == A2aMessageKind::Progress))
            ==> !rel.0,
        rel.1 == (is_authorized_envelope_settler_spec(
            target,
            actor_team,
            actor_role,
            actor_is_active_role_holder,
        ) && is_substantive_reply_for_parent_spec(parent_kind, reply_kind)),
{
    let authorized = match target {
        EnvelopeTarget::DirectTeam(dest_team) => actor_team == dest_team,
        EnvelopeTarget::RoleSeat(dest_role) => {
            actor_role == dest_role && actor_is_active_role_holder
        }
    };
    if !authorized {
        return (false, false);
    }
    let substantive = match parent_kind {
        A2aMessageKind::Dispatch => {
            reply_kind == A2aMessageKind::Result || reply_kind == A2aMessageKind::Decision
        }
        _ => {
            reply_kind == A2aMessageKind::Result
                || reply_kind == A2aMessageKind::Decision
                || reply_kind == A2aMessageKind::Critique
        }
    };
    let settles = match parent_kind {
        A2aMessageKind::Dispatch => substantive,
        _ => substantive || reply_kind == A2aMessageKind::Ack,
    };
    (settles, substantive)
}

} // verus!
