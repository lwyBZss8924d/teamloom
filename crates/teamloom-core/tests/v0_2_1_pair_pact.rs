//! Formal-derived regression tests for `LAW-05` Pair-PM Fast-Decision & Anti-Meta-Governance Pact.

use teamloom_formal::circuit::ActorRole;
use teamloom_formal::pair_pact::{
    can_product_delivery_proceed, open_pair_consultation, respond_pair_consultation,
    settle_pair_consultation_on_sla, PairConsultationPhase, PairPactError, PairResolution,
    PairVerdict,
};

#[test]
fn pair_pact_enforces_single_exchange_and_forbids_meta_loops() {
    assert_eq!(
        open_pair_consultation(1, 1, 1_000, 900_000),
        Err(PairPactError::SameTeamCannotSelfPair),
    );
    assert_eq!(
        open_pair_consultation(1, 2, 1_000, 0),
        Err(PairPactError::InvalidSlaWindow),
    );

    let init = open_pair_consultation(1, 2, 1_000, 900_000).expect("valid consultation");
    assert_eq!(init.phase, PairConsultationPhase::Proposed);
    assert_eq!(init.exchanges, 0);
    assert_eq!(init.deadline_ms, 901_000);

    // Non-pair or wrong team cannot respond.
    assert_eq!(
        respond_pair_consultation(init, 1, ActorRole::PmHeader, PairVerdict::Approve, false),
        Err(PairPactError::UnauthorizedResponder),
    );
    assert_eq!(
        respond_pair_consultation(init, 99, ActorRole::PmPair, PairVerdict::Approve, false),
        Err(PairPactError::UnauthorizedResponder),
    );

    // Single-pass repo-backed amendment settles immediately at exchanges == 1.
    let amended = respond_pair_consultation(init, 2, ActorRole::PmPair, PairVerdict::Amend, true)
        .expect("single-pass amendment");
    assert_eq!(amended.phase, PairConsultationPhase::Settled);
    assert_eq!(amended.exchanges, 1);
    assert_eq!(
        amended.resolution,
        Some(PairResolution::AdoptedRepoBackedAmendment),
    );

    // Any second round attempt is rejected with MetaLoopForbidden.
    assert_eq!(
        respond_pair_consultation(amended, 2, ActorRole::PmPair, PairVerdict::Approve, true),
        Err(PairPactError::MetaLoopForbidden),
    );
}

#[test]
fn pair_pact_resolves_subjective_ties_and_sla_expiry_without_blocking_product() {
    let init = open_pair_consultation(10, 20, 5_000, 600_000).expect("valid consultation");

    // Subjective disagreement without repository counter-evidence settles in 1 step.
    let tie = respond_pair_consultation(init, 20, ActorRole::PmPair, PairVerdict::Disagree, false)
        .expect("deterministic tie-break");
    assert_eq!(tie.phase, PairConsultationPhase::Settled);
    assert_eq!(tie.exchanges, 1);
    assert_eq!(
        tie.resolution,
        Some(PairResolution::SmallerReversibleDefault),
    );

    // Before SLA deadline, header cannot force DefaultGoSlaExpired.
    assert_eq!(
        settle_pair_consultation_on_sla(init, 10, ActorRole::PmHeader, 604_999),
        Err(PairPactError::SlaNotYetExpired),
    );

    // At or after SLA deadline, header settles cleanly and proceeds.
    let sla = settle_pair_consultation_on_sla(init, 10, ActorRole::PmHeader, 605_000)
        .expect("SLA default-go");
    assert_eq!(sla.phase, PairConsultationPhase::Settled);
    assert_eq!(sla.exchanges, 0);
    assert_eq!(sla.resolution, Some(PairResolution::DefaultGoSlaExpired));

    // Internal harness backlog items never block product PR delivery unless security/data-loss.
    assert!(can_product_delivery_proceed(true, false));
    assert!(can_product_delivery_proceed(false, false));
    assert!(!can_product_delivery_proceed(true, true));
}
