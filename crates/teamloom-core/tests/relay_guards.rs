//! Regression and reference checks for the terminal relay.
use teamloom_core::runtime::is_safe_empty_agent_prompt;
use teamloom_core::store::wake::WakeRoute;
use teamloom_formal::seat_handoff::SeatState;
use teamloom_formal::wake::{route_ready, step_relay, WakeAction};

#[test]
fn a_scrollback_prompt_never_overrides_current_input() {
    for draft in [
        "❯\n❯ draft",
        ">\n› draft",
        ">\n» an operator is typing",
        "»\n  draft on a wrapped line",
        "$ ",
        "% ",
        "worker@host:~$ ",
        "shell prompt > ",
        "> ",
        "shell$ echo \"unfinished\n> ",
        "❯\n  second line",
        "❯ pending\n  >",
        "❯ pending\n  another line\n  ›",
        "❯\nnew output",
        "❯\n────\nunknown footer",
        "❯\n[ y/n ]",
        "Do you want to proceed?\n❯",
        "esc to interrupt\n>",
        "›\u{200b}",
        "password: \n›",
        "  ",
    ] {
        assert!(!is_safe_empty_agent_prompt(draft), "{draft:?}");
    }
    for idle in [
        "❯",
        "result\n› ",
        "»",
        "───\n» \n──────",
        " ──────\n>\n──────\n? for shortcuts",
    ] {
        assert!(is_safe_empty_agent_prompt(idle), "{idle:?}");
    }
}

#[test]
fn route_parse_rejects_conflicting_or_non_literal_destinations() {
    let good = serde_json::json!({
        "team":"reader","host":"worker","session_id":"session","pane_id":"42",
        "transport":{"kind":"ssh","target":"worker"}
    });
    for (path, value) in [
        ("/pane_id", "@focused"),
        ("/transport/target", "-F"),
        ("/transport/target", "other;exit"),
        ("/team", "../unknown"),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(path).expect("field") = value.into();
        let data = serde_json::to_vec(&[bad]).expect("json");
        assert!(WakeRoute::parse_routes(&data).is_err());
    }
    let mut other = good.clone();
    other["team"] = "second".into();
    let data = serde_json::to_vec(&[good, other]).expect("json");
    assert!(WakeRoute::parse_routes(&data).is_err());
    assert!(!route_ready(false, true, SeatState::Active));
    assert!(!route_ready(true, false, SeatState::Idle));
    for state in [
        SeatState::Working,
        SeatState::Paused,
        SeatState::QuotaCooldown,
        SeatState::Offline,
        SeatState::Retired,
    ] {
        assert!(!route_ready(true, true, state));
    }
}

#[test]
fn compare_200_interruption_histories_to_a_rising_edge_oracle() {
    for seed in 0..200u32 {
        let limit = seed % 5;
        let mut state = (0, false);
        let mut observed_error = false;
        let mut budget = limit;
        let mut random = seed;
        for _ in 0..64 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let ready = random & 1024 != 0;
            let pending = random & 8192 != 0;
            let drop = random & 65536 != 0;
            let expected = match (ready, pending, drop, observed_error) {
                (false, _, _, _) => WakeAction::Defer,
                (_, true, _, _) => WakeAction::Notify,
                (_, _, true, false) if budget != 0 => {
                    budget -= 1;
                    WakeAction::Resume
                }
                _ => WakeAction::Defer,
            };
            if ready {
                observed_error = drop;
            }
            let (action, used, seen) = step_relay(ready, pending, drop, state.1, state.0, limit);
            assert_eq!(
                (action, used, seen),
                (expected, limit - budget, observed_error)
            );
            state = (used, seen);
        }
    }
    assert_eq!(
        step_relay(true, false, true, false, u32::MAX, u32::MAX).0,
        WakeAction::Defer
    );
}
