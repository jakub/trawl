// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "pure_contracts/advice.rs"]
mod advice;
#[path = "pure_contracts/call_check_parity.rs"]
mod call_check_parity;
#[path = "pure_contracts/comment_rulings.rs"]
mod comment_rulings;
#[path = "pure_contracts/complexity_parity.rs"]
mod complexity_parity;
#[path = "pure_contracts/computed_pattern.rs"]
mod computed_pattern;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "pure_contracts/dsl_meaning.rs"]
mod dsl_meaning;
#[path = "pure_contracts/eval_no_panic.rs"]
mod eval_no_panic;
#[path = "pure_contracts/flat_chain_stack.rs"]
mod flat_chain_stack;
#[path = "pure_contracts/formatting_preserves_live_verdicts.rs"]
mod formatting_preserves_live_verdicts;
#[path = "pure_contracts/live_sampling.rs"]
mod live_sampling;
#[path = "pure_contracts/now_anchor_contract.rs"]
mod now_anchor_contract;
#[path = "pure_contracts/projection_collision_parity.rs"]
mod projection_collision_parity;
#[path = "pure_contracts/tree_depth_stack.rs"]
mod tree_depth_stack;
#[path = "pure_contracts/unknown_escape.rs"]
mod unknown_escape;
