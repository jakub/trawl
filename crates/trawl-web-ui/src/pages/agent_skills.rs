// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Settings → Agent skills (ADR-0073). The browser never constructs a skill file.

use fleet_ui::{When, WhenMode};
use leptos::prelude::*;
use leptos::task::spawn_local;
use trawl_api::ErrorCode;
use trawl_api::skills::{
    GUIDANCE_MAX_BYTES, SkillChange, SkillCommit, SkillDraft, SkillOperation, SkillPublication,
};

use crate::api::{self, ApiError};
use crate::auth_return::leaves_for_sign_in;
use crate::perms;

mod custom;

type Identity = RwSignal<Option<api::MeResponse>>;

fn revoked(me: Identity, error: &ApiError) -> bool {
    if error.http_status() != Some(403) {
        return false;
    }
    // The shell builds the sidebar and command palette from the same grants.
    me.update(|user| {
        if let Some(user) = user {
            user.permissions.retain(|p| p != "skill_write");
        }
    });
    true
}

#[component]
pub fn AgentSkillsPage() -> impl IntoView {
    let me = expect_context::<Identity>();
    let allowed = move || {
        me.get()
            .is_some_and(|m| perms::can_publish_skills(&m.permissions))
    };
    let catalog = RwSignal::new(None);
    let failed = RwSignal::new(false);
    let load = move || {
        if !allowed() {
            return;
        }
        failed.set(false);
        spawn_local(async move {
            let result = api::skill_publications().await;
            if catalog.is_disposed() || leaves_for_sign_in(&result) {
                return;
            }
            match result {
                Ok(list) if !list.skills.is_empty() => catalog.set(Some(list.skills)),
                Err(e) if revoked(me, &e) => (),
                _ => failed.set(true),
            }
        });
    };
    load();

    view! {
        <div class="page skills-page">
            <div class="page-hd"><h1>"Agent skills"</h1></div>
            {move || catalog.get().map(|skills| {
                let bundled = skills.len();
                view! {
                    <section class="bundled-skills" aria-labelledby="bundled-heading">
                        <h2 id="bundled-heading">"Bundled skills"</h2>
                        <Publisher skills/>
                    </section>
                    <custom::CustomSkills bundled/>
                }
            })}
            <Show when=allowed fallback=|| view! {
                <p role="alert">"You need the skill_write permission to manage agent skills."</p>
            }>
                <Show when=move || catalog.with(Option::is_none)>
                    <Show when=move || failed.get() fallback=|| view! { <p role="status">"Loading skills…"</p> }>
                        <div>
                            <p role="alert">"Could not load agent skills."</p>
                            <button class="btn-sec" type="button" on:click=move |_| load()>"Retry"</button>
                        </div>
                    </Show>
                </Show>
            </Show>
        </div>
    }
}

#[derive(Clone, Copy)]
struct Editor {
    me: Identity,
    current: RwSignal<SkillPublication>,
    guidance: RwSignal<String>,
    phase: RwSignal<Phase>,
    generation: RwSignal<u64>,
}

#[derive(Clone)]
enum Phase {
    Idle,
    Previewing,
    Ready { commit: SkillCommit, text: String },
    Saving,
    Checking,
    Unresolved(Check),
    Error(String),
    Saved(String),
}

#[derive(Clone)]
enum Check {
    Conflict,
    Lost { revision: u64, preview_id: String },
}

impl Phase {
    fn locked(&self) -> bool {
        matches!(self, Self::Saving | Self::Checking | Self::Unresolved(_))
    }
}

impl Editor {
    fn invalidate(&self) {
        self.generation.update(|n| *n += 1);
        self.phase.set(Phase::Idle);
    }

    fn preview(self, operation: SkillOperation) {
        if self.phase.with_untracked(Phase::locked) {
            return;
        }
        self.invalidate();
        let generation = self.generation.get_untracked();
        let draft = self.current.with_untracked(|s| SkillDraft {
            name: s.name.clone(),
            expected_revision: s.revision,
            operation,
            guidance: match operation {
                SkillOperation::Publish => self.guidance.get_untracked(),
                SkillOperation::Reset => String::new(),
            },
        });
        self.phase.set(Phase::Previewing);
        spawn_local(async move {
            let result = api::preview_skill(&draft).await;
            if self.generation.try_get_untracked() != Some(generation)
                || leaves_for_sign_in(&result)
            {
                return;
            }
            match result {
                Ok(preview) => self.phase.set(Phase::Ready {
                    commit: SkillCommit {
                        draft,
                        preview_id: preview.preview_id,
                        proof: preview.proof,
                    },
                    text: preview.text,
                }),
                Err(e) => self.failure(&e, None),
            }
        });
    }

    fn commit(self) {
        let Phase::Ready { commit, .. } = self.phase.get_untracked() else {
            return;
        };
        self.phase.set(Phase::Saving);
        spawn_local(async move {
            let result = api::commit_skill(&commit).await;
            if self.phase.is_disposed() || leaves_for_sign_in(&result) {
                return;
            }
            match result {
                Ok(skill) => self.saved(skill, commit.draft.operation),
                Err(e) => self.failure(&e, Some(commit)),
            }
        });
    }

    fn failure(self, error: &ApiError, commit: Option<SkillCommit>) {
        if revoked(self.me, error) {
            return;
        }
        if error.http_status() == Some(409) && error.code() == Some(&ErrorCode::SkillConflict) {
            self.check(Check::Conflict);
        } else if let Some(commit) = commit
            && !matches!(error.http_status(), Some(400..=499))
        {
            self.check(Check::Lost {
                revision: commit.draft.expected_revision + 1,
                preview_id: commit.preview_id,
            });
        } else {
            self.phase.set(Phase::Error(format!(
                "Could not apply this change. {error}"
            )));
        }
    }

    fn saved(self, skill: SkillPublication, operation: SkillOperation) {
        // Reset may have been previewed with a different, unsaved edit in the box.
        if !untrack(|| self.edited()) || operation == SkillOperation::Publish {
            self.guidance.set(skill.guidance.clone());
        }
        self.current.set(skill);
        self.phase.set(Phase::Saved(match operation {
            SkillOperation::Publish => "Guidance published.".into(),
            SkillOperation::Reset => "Reset to the bundled definition.".into(),
        }));
    }

    fn edited(self) -> bool {
        self.current
            .with(|s| self.guidance.with(|text| text != &s.guidance))
    }

    fn check(self, check: Check) {
        self.phase.set(Phase::Checking);
        spawn_local(async move {
            let result = self.read_back(&check).await;
            if self.phase.is_disposed() || leaves_for_sign_in(&result) {
                return;
            }
            match result {
                Ok((skill, Some(change))) if skill.revision == change.revision => {
                    self.saved(skill, change.operation);
                }
                Ok((skill, confirmed)) => {
                    self.current.set(skill);
                    let message = match (check, confirmed) {
                        (_, Some(change)) => format!("Your change was saved at revision {} and later replaced. Review the current guidance before publishing again.", change.revision),
                        (Check::Lost { revision, .. }, None) if self.current.with_untracked(|s| s.revision < revision) =>
                            "No change recorded yet. Preview again to retry.".into(),
                        _ => "The skill or preview changed. Review the current guidance and preview again.".into(),
                    };
                    self.phase.set(Phase::Error(message));
                }
                Err(e) if revoked(self.me, &e) => (),
                Err(_) => self.phase.set(Phase::Unresolved(check)),
            }
        });
    }

    // The head alone cannot distinguish a lost reply followed by another
    // publisher's edit. Check our exact slot before allowing a new preview.
    async fn read_back(
        self,
        check: &Check,
    ) -> Result<(SkillPublication, Option<SkillChange>), ApiError> {
        let name = self.current.with_untracked(|s| s.name.clone());
        let skill = api::skill_publications()
            .await?
            .skills
            .into_iter()
            .find(|s| s.name == name)
            .ok_or(ApiError::Refused("Missing skill."))?;
        let confirmed = match check {
            Check::Conflict => None,
            Check::Lost {
                revision,
                preview_id,
            } => {
                match api::skill_change(&name, *revision).await {
                    // A 404 can race an in-flight commit. Retry against the same
                    // revision only, so exactly one of the two can succeed.
                    Err(e)
                        if e.http_status() == Some(404)
                            && e.code() == Some(&ErrorCode::NotFound)
                            && skill.revision < *revision =>
                    {
                        None
                    }
                    Err(e) => return Err(e),
                    Ok(change) if change.revision != *revision || skill.revision < *revision => {
                        return Err(ApiError::Refused("The revision changed during read-back."));
                    }
                    Ok(change) => (change.preview_id == *preview_id).then_some(change),
                }
            }
        };
        Ok((skill, confirmed))
    }
}

#[component]
fn Publisher(skills: Vec<SkillPublication>) -> impl IntoView {
    let me = expect_context::<Identity>();
    let mut editors = Vec::new();
    let mut options = Vec::new();
    for skill in skills {
        let name = skill.name.clone();
        editors.push(Editor {
            me,
            guidance: RwSignal::new(skill.guidance.clone()),
            current: RwSignal::new(skill),
            phase: RwSignal::new(Phase::Idle),
            generation: RwSignal::new(0),
        });
        options.push(view! { <option value=name.clone()>{name.clone()}</option> });
    }
    let selected = RwSignal::new(editors[0]);
    let drafts = editors.clone();
    let switch = move |ev| {
        let name = event_target_value(&ev);
        if let Some(&editor) = editors
            .iter()
            .find(|e| e.current.with_untracked(|s| s.name == name))
        {
            let old = selected.get_untracked();
            if old
                .phase
                .with_untracked(|p| matches!(p, Phase::Ready { .. } | Phase::Previewing))
            {
                old.invalidate();
            }
            selected.set(editor);
        }
    };

    view! {
        <Show when=move || me.get().is_some_and(|m| perms::can_publish_skills(&m.permissions))
            fallback=move || drafts.iter().filter(|e| e.edited()).map(|e| view! {
                <div>
                    <p>"Unsaved draft for "{e.current.with(|s| s.name.clone())}</p>
                    <pre tabindex="0">{e.guidance.get()}</pre>
                </div>
            }).collect_view()
        >
        <div class="skill-picker">
            <label for="skill-name">"Skill"</label>
            <select id="skill-name" class="btn-sec" on:change=switch.clone()
                disabled=move || selected.get().phase.with(|p| matches!(p, Phase::Saving | Phase::Checking))
            >
                {options.clone()}
            </select>
            {move || selected.get().current.with(|s| s.last_change.clone()).map_or_else(
                || view! { <span>"Bundled only · No changes yet"</span> }.into_any(),
                |change| view! {
                    <span>
                        {match change.operation {
                            SkillOperation::Publish => "Published",
                            SkillOperation::Reset => "Reset",
                        }}
                        " by " <bdi>{change.actor.name}</bdi>" ("{change.actor.prefix}") · "
                        <When ts=change.at mode=WhenMode::Absolute/>
                        " · Revision "{change.revision}
                    </span>
                }.into_any()
            )}
        </div>
        {move || view! { <SkillPanel editor=selected.get()/> }}
        </Show>
    }
}

#[component]
fn SkillPanel(editor: Editor) -> impl IntoView {
    let input = NodeRef::<leptos::html::Textarea>::new();
    let Editor {
        guidance,
        current,
        phase,
        ..
    } = editor;
    let locked = move || phase.with(Phase::locked);
    let invalid = move || guidance.with(|s| s.len() > GUIDANCE_MAX_BYTES || s.contains('\0'));
    let waiting = move || locked() || phase.with(|p| matches!(p, Phase::Previewing));
    let edit = move |ev| {
        if !phase.with_untracked(Phase::locked) {
            editor.invalidate();
            guidance.set(event_target_value(&ev));
        }
    };
    view! {
        <div class="skill-columns">
            <section>
                <div class="skill-label">
                    <label for="skill-guidance">"Local guidance"</label>
                    <span>{move || if editor.edited() { "Unsaved · " } else { "" }}"Markdown"</span>
                </div>
                <p id="skill-expiry">"Unsaved drafts disappear when your session expires."</p>
                <textarea id="skill-guidance" node_ref=input rows="9" spellcheck="false" autocomplete="off"
                    aria-describedby="skill-expiry skill-limit skill-audience" readonly=locked
                    aria-invalid=move || invalid().to_string()
                    prop:value=move || guidance.get() on:input=edit
                    placeholder="Add instructions for this installation…"
                />
                <div class="skill-limit" id="skill-limit" class:invalid=invalid>
                    {move || guidance.with(String::len)}" / "{GUIDANCE_MAX_BYTES}" bytes"
                    {move || guidance.with(|s| s.contains('\0')).then_some(" · Remove null characters.")}
                </div>
                <p id="skill-audience">
                    <strong>"Every key with query access"</strong>" can read this guidance. Agents may act on it, share it with model providers or keep a copy after reset. Keep secrets out."
                </p>
                <div class="skill-actions">
                    <button type="button" class="btn-pri"
                        disabled=move || waiting() || invalid() || guidance.with(|s| s.trim().is_empty())
                        on:click=move |_| editor.preview(SkillOperation::Publish)>"Preview"</button>
                    <button type="button" class="btn-sec"
                        disabled=move || waiting() || current.with(|s| s.guidance.is_empty())
                        on:click=move |_| editor.preview(SkillOperation::Reset)>"Preview reset"</button>
                </div>
                <Feedback editor/>
                <Show when=move || editor.edited()>
                    <details>
                        <summary>"Current published guidance"</summary>
                        <pre tabindex="0">{move || current.with(|s| if s.guidance.is_empty() {
                            "No local guidance.".into()
                        } else {
                            s.guidance.clone()
                        })}</pre>
                    </details>
                </Show>
            </section>
            <section>
                {move || if let Phase::Ready { commit, text } = phase.get() {
                    view! { <Preview editor input operation=commit.draft.operation text/> }.into_any()
                } else {
                    view! {
                        <div class="skill-label"><h2>"Bundled definition"</h2><span>"Read only"</span></div>
                        <pre tabindex="0" aria-label="Bundled definition">{move || current.with(|s| s.bundled.clone())}</pre>
                    }.into_any()
                }}
            </section>
        </div>
    }
}

#[component]
fn Feedback(editor: Editor) -> impl IntoView {
    let phase = editor.phase;
    view! {
        <div role="status">
            {move || match phase.get() {
                Phase::Idle | Phase::Ready { .. } => None,
                Phase::Previewing => Some("Preparing preview…".into()),
                Phase::Saving => Some("Saving…".into()),
                Phase::Checking => Some("Checking the published revision…".into()),
                Phase::Saved(message) | Phase::Error(message) => Some(message),
                Phase::Unresolved(_) => Some("Could not confirm the published revision. Your draft is still here.".into()),
            }}
        </div>
        {move || if let Phase::Unresolved(check) = phase.get() {
            Some(view! { <button class="btn-sec" type="button"
                on:click=move |_| editor.check(check.clone())>"Check again"</button> })
        } else { None }}
    }
}

// The exact file stays in its own text node. Use ASCII for the affected
// lines so bidi shaping cannot move an escape and a literal backslash
// cannot masquerade as one. Line numbers refer to the combined file.
fn affected_lines(text: &str) -> String {
    let hidden = js_sys::RegExp::new(
        r"(?![\t\n])[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Zl}\p{Zp}]",
        "u",
    );
    text.split('\n')
        .enumerate()
        .filter(|(_, line)| hidden.test(line))
        .map(|(index, line)| {
            let escaped: String = line.chars().flat_map(char::escape_default).collect();
            format!("{}  {escaped}", index + 1)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[component]
fn Preview(
    editor: Editor,
    input: NodeRef<leptos::html::Textarea>,
    operation: SkillOperation,
    text: String,
) -> impl IntoView {
    let preview = NodeRef::<leptos::html::Pre>::new();
    Effect::new(move |_| {
        if let Some(pre) = preview.get() {
            let _ = pre.focus();
        }
    });
    // Restore focus while closing the preview. A later save response must
    // leave focus wherever the publisher has moved it.
    let return_to_draft = move || {
        if let Some(field) = input.get_untracked() {
            let _ = field.focus();
        }
    };
    let reset = operation == SkillOperation::Reset;
    let lines = affected_lines(&text);
    let warning = (!lines.is_empty()).then_some("skill-hidden");
    let action = match (reset, warning.is_some()) {
        (true, true) => "Reset with hidden characters",
        (false, true) => "Publish with hidden characters",
        (true, false) => "Reset",
        (false, false) => "Publish",
    };
    view! {
        <div class="skill-label">
            <h2>{if reset { "Reset preview" } else { "Publication preview" }}</h2>
            <span>"SKILL.md · "{text.len()}" bytes"</span>
        </div>
        <pre tabindex="0" node_ref=preview aria-label="SKILL.md preview" aria-describedby=warning>{text}</pre>
        {warning.map(|id| view! {
            <p id=id>
                <strong>"Some characters can hide or reorder text."</strong>
                " Review the escaped lines below. The file keeps the original characters."
            </p>
            <pre tabindex="0" aria-label="Affected lines" aria-describedby=id>{lines}</pre>
        })}
        <p>{if reset {
            "Reset removes all published guidance. Clients may keep earlier copies."
        } else {
            "Publish this file for every key with query access."
        }}</p>
        <div class="skill-actions">
            <button class=if reset { "btn-danger" } else { "btn-pri" }
                type="button" aria-describedby=warning on:click=move |_| {
                    editor.commit();
                    return_to_draft();
                }>
                {action}
            </button>
            <button class="btn-sec" type="button" on:click=move |_| {
                editor.invalidate();
                return_to_draft();
            }>"Cancel"</button>
        </div>
    }
}
