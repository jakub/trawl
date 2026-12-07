# A lint suppression states its reason and fails when stale

status: accepted (2026-12-06); amended (2026-12-07): both lints are `deny`, because `#[allow(warnings)]` silences a `warn` lint, see the Amendment.

On 2026-12-06, trawl had about 540 lint suppressions (`#[allow(...)]` and `#[cfg_attr(..., allow(...))]`) without a reason. A clippy run with every outer `allow` changed to `expect` reported 102 of them as unfulfilled: the lint no longer fired, so the suppression did nothing. Nothing reports such a suppression, so it stays and hides the lint from the next change that trips it. This ADR sets one rule for every suppression in the workspace.

## Decision

**Every suppression carries `reason = "..."`, and the default form is `#[expect]`.** The workspace sets `clippy::allow_attributes_without_reason` and `clippy::allow_attributes` to `warn`. `trawl-crashdump` does not inherit `[workspace.lints]`, so its own `[lints.clippy]` table sets both lints too. The level is `warn`, like the rest of the pedantic set, because CI and lefthook already run clippy with `-D warnings`. *(Amended 2026-12-07: both lints are `deny`. See the amendment of that date.)* `#[expect]` raises rustc's `unfulfilled_lint_expectations` when the lint it suppresses stops firing, so a stale suppression fails the build that stopped needing it. `unfulfilled_lint_expectations` stays at rustc's default level. The release script builds macOS and aarch64 without `-D warnings`, and a `deny` there would fail a tag build on a platform that no clippy leg checks.

**A suppression takes the narrowest form that every build can check.**

1. If the lint fires in every build that compiles the item, use `#[expect(lint, reason = "...")]`.
2. If a cfg names the builds where the lint fires, use `#[cfg_attr(<that cfg>, expect(lint, reason = "..."))]`. Examples are `not(test)`, `all(not(target_arch = "wasm32"), not(test))` and `not(any(test, feature = "test-support"))`.
3. If a module is compiled into several test binaries or targets that each use a different part of it, keep an inner `#![allow(lint, reason = "...")]`. Inner attributes are exempt from `allow_attributes`.
4. If the lint depends on an integer width that changes between operating systems, such as `mode_t`, `st_dev` or `st_nlink`, keep `#[allow(lint, reason = "...")]` with `#[expect(clippy::allow_attributes, reason = "...")]` directly above it. CI runs clippy only on x86_64 Linux and wasm32, so an `expect` there would pass CI and fail lefthook on macOS.

Forms 3 and 4 cannot report that they went stale. Each one is a reviewed exception, and the pull request that adds one lists it.

**`clippy::too_many_lines` does not apply to test code.** Each library root carries `#![cfg_attr(test, allow(clippy::too_many_lines, reason = "..."))]`. Each integration-test file with a long test carries an inner `#![allow(clippy::too_many_lines, reason = "...")]`. About 108 of the 177 length suppressions were on tests, and their reasons repeated the shape of the test, such as "one row per case". A long production function still needs an `#[expect]` with a reason. An item-level `expect` overrides the crate-level allow, so the production check holds in the test build as well.

**A reason states a fact that a reader can check at that site.** For a cast, the reason names the bound, the unit or the type that makes the conversion safe. For `disallowed_methods`, it names the owner and the ADR. A reason that is true of every function, such as "function is long" or "cast is safe", does not count. Identical reasons are correct when the sites share one fact. If an existing trailing comment states an accurate fact about that one lint, it moves into `reason` word for word and the comment goes. Otherwise the reason is rewritten. A `// SAFETY:` comment stays, because it says why the unsafe code is sound and the reason says why the code needs `unsafe`.

**CI lints the build that ships.** The `clippy` job also runs `cargo clippy --workspace --lib --bins --no-default-features --features trawl-cli/clipboard`. Test targets turn on `test-support` through self dev-dependencies, so the `--all-targets` run never compiles code gated on `not(feature = "test-support")`. The release script builds the CLI with `clipboard`, which no CI clippy run enabled before.

## Considered options

- **A reason only, without `allow_attributes`.** Every suppression would explain itself, but none would report that it went stale. That meets half the goal.
- **`allow` `clippy::too_many_lines` in the whole workspace.** This removes the most repetitive reasons, but a new long production function would then arrive with no prompt for review.
- **`deny` instead of `warn`.** No gate gets stricter, because every gate already passes `-D warnings`. Local runs without that flag would stop at the first crate. *(Adopted 2026-12-07: a gate does get stricter. See the amendment.)*

## Amendment (2026-12-07): both lints are `deny`

The 2026-12-06 decision assumed `-D warnings` makes `warn` and `deny` equal. It does not. `#[allow(warnings)]` allows every lint at the `warn` level, and the two lints are checked inside the scope of the attribute that trips them. So a bare `#[allow(warnings)]` silenced both lints on itself and on everything under it, and `-D warnings` never saw a warning to promote. A probe crate on 1.98.0 showed:

| Level | Bare `#[allow(warnings)]` | `#[allow(warnings, reason = "...")]` | Stacked escape (`#[expect(clippy::allow_attributes, reason)]` over a reasoned `allow`) |
| - | - | - | - |
| `warn` | silent | silent | compiles |
| `deny` | both lints fire | `allow_attributes` fires | compiles |
| `forbid` | both lints fire | `allow_attributes` fires | E0453, the `expect` conflicts with `forbid` |

**The rule.** `clippy::allow_attributes` and `clippy::allow_attributes_without_reason` are `deny` in `[workspace.lints.clippy]` and in `trawl-crashdump`'s own table. A local run without `-D warnings` now stops at the first crate with a bare `allow`, which is the intent. `forbid` is not used, because it rejects the stacked escape that the OS-width casts need.

An inner `#![allow(warnings, reason = "...")]` still passes, because `allow_attributes` does not check inner attributes. Like every inner allow, it is a reviewed exception.
