// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Custom skills on Settings → Agent skills (ADR-0073). Drafts live only in
//! this page. The server builds every file, so the browser shows its preview
//! and binds the commit to that preview.

use std::collections::HashMap;

use fleet_ui::{When, WhenMode};
use leptos::prelude::*;
use leptos::task::spawn_local;
use trawl_api::ErrorCode;
use trawl_api::skills::{
    CustomDraft, CustomOperation, CustomSkill, SKILL_CATALOG_LIMIT, SKILL_DESCRIPTION_MAX_CHARS,
    SKILL_MAX_BYTES, SkillChange, SkillCommit, valid_custom_name,
};

use super::{Identity, affected_lines, revoked};
use crate::api::{self, ApiError};
use crate::auth_return::leaves_for_sign_in;
use crate::perms;

// Preserve which fields the publisher changed, even across a failed reload.
#[derive(Clone, Copy)]
struct Edits {
    revision: u64,
    description: bool,
    body: bool,
}

#[derive(Clone)]
enum Load {
    Loading(Option<Edits>),
    Failed(Option<Edits>),
    Ready(CustomSkill),
}

#[derive(Clone, Copy, PartialEq)]
enum Lists {
    Loading,
    Ready,
    Failed,
}

#[derive(Clone)]
enum Phase {
    Idle,
    Previewing,
    Ready {
        commit: SkillCommit<CustomDraft>,
        text: String,
    },
    Saving,
    Checking,
    Unresolved(Check),
    Error(String),
    Saved(String),
}

impl Phase {
    fn locked(&self) -> bool {
        matches!(self, Self::Saving | Self::Checking | Self::Unresolved(_))
    }
}

#[derive(Clone)]
enum Check {
    Conflict,
    Lost { revision: u64, preview_id: String },
}

/// Shared page state. Lists are refreshed after every settled change.
#[derive(Clone, Copy)]
struct Catalog {
    me: Identity,
    active: RwSignal<Vec<String>>,
    count_known: RwSignal<bool>,
    retired: RwSignal<Vec<String>>,
    retired_next: RwSignal<Option<String>>,
    lists: RwSignal<Lists>,
    list_generation: RwSignal<u64>,
    /// `None` is the new-skill form.
    selected: RwSignal<Option<String>>,
    editors: StoredValue<HashMap<String, Editor>>,
    creator: Editor,
    capacity: usize,
    /// Editors outlive the panel that first shows them.
    owner: StoredValue<Owner>,
}

/// One target's private draft. A loaded record never changes its name.
#[derive(Clone, Copy)]
struct Editor {
    catalog: StoredValue<Option<Catalog>>,
    creator: bool,
    record: RwSignal<Load>,
    name: RwSignal<String>,
    description: RwSignal<String>,
    body: RwSignal<String>,
    phase: RwSignal<Phase>,
    generation: RwSignal<u64>,
}

impl Editor {
    fn new(record: Load, creator: bool) -> Self {
        let (description, body, name) = match &record {
            Load::Ready(skill) => (
                skill.description.clone(),
                skill.body.clone(),
                skill.name.clone(),
            ),
            _ => Default::default(),
        };
        Self {
            catalog: StoredValue::new(None),
            creator,
            record: RwSignal::new(record),
            name: RwSignal::new(name),
            description: RwSignal::new(description),
            body: RwSignal::new(body),
            phase: RwSignal::new(Phase::Idle),
            generation: RwSignal::new(0),
        }
    }

    fn catalog(self) -> Catalog {
        self.catalog
            .get_value()
            .expect("editor is attached to the page")
    }

    fn skill(self) -> Option<CustomSkill> {
        self.record.with(|r| match r {
            Load::Ready(skill) => Some(skill.clone()),
            _ => None,
        })
    }

    fn creating(self) -> bool {
        self.creator
    }

    fn edits(self) -> Option<Edits> {
        self.record.with(|record| match record {
            Load::Ready(skill) => {
                let description = self.description.with(|d| d != &skill.description);
                let body = self.body.with(|b| b != &skill.body);
                (description || body).then_some(Edits {
                    revision: skill.revision,
                    description,
                    body,
                })
            }
            Load::Loading(draft) | Load::Failed(draft) => *draft,
        })
    }

    fn update_record(self, skill: CustomSkill) {
        // Compare both fields to the old publication before replacing either.
        // Editing the instructions must not pin a superseded description.
        let edits = untrack(|| self.edits());
        if !edits.is_some_and(|e| e.description) {
            self.description.set(skill.description.clone());
        }
        if !edits.is_some_and(|e| e.body) {
            self.body.set(skill.body.clone());
        }
        self.record.set(Load::Ready(skill));
    }

    fn edited(self) -> bool {
        if self.creating() {
            self.name.with(|n| !n.is_empty())
                || self.description.with(|d| !d.is_empty())
                || self.body.with(|b| !b.is_empty())
        } else {
            self.edits().is_some()
        }
    }

    fn invalidate(self) {
        self.generation.update(|n| *n += 1);
        self.phase.set(Phase::Idle);
    }

    fn load(self) {
        // An uncertain commit must still be checked against its own receipt.
        if self.creating() || self.phase.with_untracked(Phase::locked) {
            return;
        }
        let draft = untrack(|| self.edits());
        let name = self.name.get_untracked();
        self.invalidate();
        let generation = self.generation.get_untracked();
        self.record.set(Load::Loading(draft));
        spawn_local(async move {
            let result = api::custom_skill(&name).await;
            if self.generation.try_get_untracked() != Some(generation)
                || leaves_for_sign_in(&result)
            {
                return;
            }
            match result {
                Ok(skill) => {
                    let changed = draft.is_some_and(|e| e.revision != skill.revision);
                    let catalog = self.catalog();
                    if catalog.observe(&skill) {
                        catalog.refresh();
                    }
                    self.update_record(skill);
                    if changed && untrack(|| self.edited()) {
                        self.phase.set(Phase::Error(
                            "The published version changed. Your unsaved edit is still here. Review the current version before publishing.".into()
                        ));
                    }
                }
                Err(e) if revoked(self.catalog().me, &e) => (),
                Err(_) => self.record.set(Load::Failed(draft)),
            }
        });
    }

    fn preview(self, operation: CustomOperation) {
        if self.phase.with_untracked(Phase::locked) {
            return;
        }
        self.invalidate();
        let generation = self.generation.get_untracked();
        let content = matches!(operation, CustomOperation::Create | CustomOperation::Edit);
        let draft = CustomDraft {
            name: self.name.get_untracked(),
            expected_revision: untrack(|| self.skill()).map_or(0, |s| s.revision),
            operation,
            description: if content {
                self.description.get_untracked()
            } else {
                String::new()
            },
            body: if content {
                self.body.get_untracked()
            } else {
                String::new()
            },
        };
        self.phase.set(Phase::Previewing);
        spawn_local(async move {
            let result = api::preview_custom(&draft).await;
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
            let result = api::commit_custom(&commit).await;
            if self.phase.is_disposed() || leaves_for_sign_in(&result) {
                return;
            }
            match result {
                Ok(skill) => self.saved(skill, commit.draft.operation),
                Err(e) => self.failure(&e, Some(commit)),
            }
        });
    }

    fn failure(self, error: &ApiError, commit: Option<SkillCommit<CustomDraft>>) {
        if revoked(self.catalog().me, error) {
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

    fn saved(self, skill: CustomSkill, operation: CustomOperation) {
        let catalog = self.catalog();
        let message = match operation {
            CustomOperation::Create => "Custom skill created.",
            CustomOperation::Edit => "Changes published.",
            CustomOperation::Retire => "Custom skill retired. Clients may keep earlier copies.",
            CustomOperation::Restore => "Custom skill restored.",
        };
        catalog.observe(&skill);
        let target = if untrack(|| self.creating()) {
            // The form starts over. The new record gets its own editor.
            let created = catalog.adopt(Load::Ready(skill.clone()));
            catalog.editors.update_value(|map| {
                map.insert(skill.name.clone(), created);
            });
            self.name.set(String::new());
            self.description.set(String::new());
            self.body.set(String::new());
            self.phase.set(Phase::Idle);
            catalog.selected.set(Some(skill.name.clone()));
            created
        } else {
            self.update_record(skill);
            self
        };
        target.phase.set(Phase::Saved(message.into()));
        catalog.refresh();
    }

    fn check(self, check: Check) {
        self.phase.set(Phase::Checking);
        spawn_local(async move {
            let result = self.read_back(&check).await;
            if self.phase.is_disposed() || leaves_for_sign_in(&result) {
                return;
            }
            let name = self.name.get_untracked();
            match result {
                Ok((Some(skill), Some(change))) if skill.revision == change.revision => {
                    self.saved(skill, change.operation);
                }
                Ok((skill, confirmed)) => {
                    let creating = untrack(|| self.creating());
                    let revision = skill.as_ref().map(|s| s.revision);
                    let retired = skill.as_ref().is_some_and(|s| s.retired);
                    if let Some(skill) = skill {
                        self.catalog().observe(&skill);
                        if !creating {
                            self.update_record(skill);
                        }
                    }
                    let message = match (&check, confirmed) {
                        (_, Some(change)) => format!(
                            "Your change was saved at revision {} and later replaced. Review the current version before publishing again.",
                            change.revision
                        ),
                        (
                            Check::Lost {
                                revision: expected, ..
                            },
                            None,
                        ) if revision.is_none_or(|r| r < *expected) => {
                            "No change recorded yet. Preview again to retry.".into()
                        }
                        (_, None) if creating && revision.is_some() => format!(
                            "{name} already exists{}. Names are never reused. Choose another name.",
                            if retired { " as a retired skill" } else { "" }
                        ),
                        (_, None) if retired => {
                            let mut message =
                                format!("{name} is retired. Restore it before editing.");
                            if untrack(|| self.edited()) {
                                message.push_str(" Your unsaved text is still here.");
                            }
                            message
                        }
                        _ => format!(
                            "{name} or its preview changed. Review the current version and preview again."
                        ),
                    };
                    self.phase.set(Phase::Error(message));
                    self.catalog().refresh();
                }
                Err(e) if revoked(self.catalog().me, &e) => (),
                Err(_) => self.phase.set(Phase::Unresolved(check)),
            }
        });
    }

    // The head alone cannot distinguish a lost reply followed by another
    // publisher's change. Check our exact revision before a new preview.
    async fn read_back(
        self,
        check: &Check,
    ) -> Result<(Option<CustomSkill>, Option<SkillChange<CustomOperation>>), ApiError> {
        let name = self.name.get_untracked();
        let skill = match api::custom_skill(&name).await {
            Ok(skill) => Some(skill),
            Err(e) if not_found(&e) => None,
            Err(e) => return Err(e),
        };
        let head = skill.as_ref().map_or(0, |s| s.revision);
        let confirmed = match check {
            Check::Conflict => None,
            Check::Lost {
                revision,
                preview_id,
            } => match api::custom_change(&name, *revision).await {
                // A 404 can race an in-flight commit. A retry previews against
                // the same revision, so only one of the two can succeed.
                Err(e) if not_found(&e) && head < *revision => None,
                Err(e) => return Err(e),
                Ok(change) if change.revision != *revision || head < *revision => {
                    return Err(ApiError::Refused("The revision changed during read-back."));
                }
                Ok(change) => (change.preview_id == *preview_id).then_some(change),
            },
        };
        Ok((skill, confirmed))
    }
}

fn not_found(error: &ApiError) -> bool {
    error.http_status() == Some(404) && error.code() == Some(&ErrorCode::NotFound)
}

impl Catalog {
    fn adopt(self, record: Load) -> Editor {
        let editor = self
            .owner
            .with_value(|owner| owner.with(|| Editor::new(record, false)));
        editor.catalog.set_value(Some(self));
        editor
    }

    fn editor(self, name: &str) -> Editor {
        if let Some(editor) = self.editors.with_value(|map| map.get(name).copied()) {
            return editor;
        }
        let editor = self.adopt(Load::Loading(None));
        editor.name.set(name.to_owned());
        self.editors.update_value(|map| {
            map.insert(name.to_owned(), editor);
        });
        editor
    }

    fn current(self) -> Editor {
        match self.selected.get() {
            Some(name) => self.editor(&name),
            None => self.creator,
        }
    }

    fn select(self, target: Option<String>) {
        let old = untrack(|| self.current());
        if old
            .phase
            .with_untracked(|p| matches!(p, Phase::Ready { .. } | Phase::Previewing))
        {
            old.invalidate();
        }
        // Cache private edits, but recheck the published state on every open.
        if let Some(name) = &target {
            self.editor(name).load();
        }
        self.selected.set(target);
    }

    fn taken(self, name: &str) -> bool {
        self.active.with(|a| a.iter().any(|n| n == name))
            || self.retired.with(|r| r.iter().any(|n| n == name))
            || self.editors.with_value(|map| map.contains_key(name))
    }

    fn full(self) -> bool {
        self.count() == Some(self.capacity)
    }

    fn count(self) -> Option<usize> {
        self.count_known.get().then(|| self.active.with(Vec::len))
    }

    // A confirmed record takes precedence over the last list snapshot, even
    // if the refresh stalls or fails. Never infer the total from one record.
    fn observe(self, skill: &CustomSkill) -> bool {
        let (from, to) = if skill.retired {
            (self.active, self.retired)
        } else {
            (self.retired, self.active)
        };
        let contains = |names: &Vec<String>| names.binary_search(&skill.name).is_ok();
        if !from.with_untracked(contains) && to.with_untracked(contains) {
            return false;
        }
        from.update(|names| names.retain(|n| n != &skill.name));
        to.update(|names| {
            if let Err(index) = names.binary_search(&skill.name) {
                names.insert(index, skill.name.clone());
            }
        });
        // Another publisher freed a slot outside this snapshot.
        if self.active.with_untracked(Vec::len) > self.capacity {
            self.count_known.set(false);
        }
        true
    }

    fn refresh(self) {
        self.list_generation.update(|n| *n += 1);
        let generation = self.list_generation.get_untracked();
        self.lists.set(Lists::Loading);
        self.retired_next.set(None);
        spawn_local(async move {
            let active = api::custom_skills(false, None).await;
            if leaves_for_sign_in(&active) {
                return;
            }
            let retired = match &active {
                Ok(_) => api::custom_skills(true, None).await,
                Err(e) => Err(e.clone()),
            };
            if self.list_generation.try_get_untracked() != Some(generation)
                || leaves_for_sign_in(&retired)
            {
                return;
            }
            match (active, retired) {
                (Ok(active), Ok(retired)) => {
                    self.active.set(active.names);
                    self.count_known.set(true);
                    self.retired.set(retired.names);
                    self.retired_next.set(retired.next_after);
                    self.lists.set(Lists::Ready);
                }
                (Err(e), _) | (_, Err(e)) if revoked(self.me, &e) => (),
                _ => self.lists.set(Lists::Failed),
            }
        });
    }

    fn more_retired(self) {
        let Some(after) = self.retired_next.get_untracked() else {
            return;
        };
        let generation = self.list_generation.get_untracked();
        spawn_local(async move {
            let result = api::custom_skills(true, Some(&after)).await;
            if self.list_generation.try_get_untracked() != Some(generation)
                || self.retired_next.get_untracked().as_deref() != Some(after.as_str())
                || leaves_for_sign_in(&result)
            {
                return;
            }
            match result {
                Ok(page) => {
                    self.retired.update(|names| names.extend(page.names));
                    self.retired_next.set(page.next_after);
                    self.lists.set(Lists::Ready);
                }
                Err(e) if revoked(self.me, &e) => (),
                Err(_) => self.lists.set(Lists::Failed),
            }
        });
    }
}

#[component]
pub(super) fn CustomSkills(bundled: usize) -> impl IntoView {
    let me = expect_context::<Identity>();
    let creator = Editor::new(Load::Failed(None), true);
    let catalog = Catalog {
        me,
        active: RwSignal::new(Vec::new()),
        count_known: RwSignal::new(false),
        retired: RwSignal::new(Vec::new()),
        retired_next: RwSignal::new(None),
        lists: RwSignal::new(Lists::Loading),
        list_generation: RwSignal::new(0),
        selected: RwSignal::new(None),
        editors: StoredValue::new(HashMap::new()),
        creator,
        capacity: SKILL_CATALOG_LIMIT.saturating_sub(bundled),
        owner: StoredValue::new(Owner::current().expect("components run under an owner")),
    };
    creator.catalog.set_value(Some(catalog));
    catalog.refresh();
    let allowed = move || {
        me.get()
            .is_some_and(|m| perms::can_publish_skills(&m.permissions))
    };
    let drafts = move || {
        let mut editors = vec![creator];
        catalog
            .editors
            .with_value(|map| editors.extend(map.values().copied()));
        editors
            .into_iter()
            .filter(|e| e.edited())
            .map(|e| {
                view! {
                    <div>
                        <p>"Unsaved custom skill draft "<bdi>{e.name.get()}</bdi></p>
                        <pre tabindex="0">{e.description.get()}"\n\n"{e.body.get()}</pre>
                    </div>
                }
            })
            .collect_view()
    };
    let switch = move |ev| {
        let value = event_target_value(&ev);
        catalog.select((!value.is_empty()).then_some(value));
    };
    let busy = move || {
        catalog
            .current()
            .phase
            .with(|p| matches!(p, Phase::Saving | Phase::Checking))
    };

    view! {
        <section class="custom-skills" aria-labelledby="custom-heading">
        <Show when=allowed fallback=drafts>
            <div class="skill-label">
                <h2 id="custom-heading">"Custom skills"</h2>
                <span id="custom-capacity">{move || catalog.count().map(|count| format!(
                    "{count} of {} custom slots in use", catalog.capacity
                ))}</span>
            </div>
            <p class="custom-intro">"Publish a procedure for this installation. Names are permanent. Retiring a skill hides it from clients and keeps its name for a later restore."</p>
            <Show when=move || catalog.lists.get() == Lists::Failed>
                <div class="skill-actions">
                    <p role="status">"Could not load the custom skill lists."</p>
                    <button class="btn-sec" type="button" on:click=move |_| {
                        catalog.refresh();
                        untrack(|| catalog.current()).load();
                    }>"Reload lists"</button>
                </div>
            </Show>
            <div class="skill-picker">
                <label for="custom-pick">"Custom skill"</label>
                <select id="custom-pick" class="btn-sec" on:change=switch disabled=busy>
                    // Each option carries its own selection, so replacing the
                    // list after a change cannot leave the wrong one shown.
                    <option value="" prop:selected=move || catalog.selected.with(Option::is_none)>"New custom skill"</option>
                    {move || catalog.active.get().into_iter().map(|name| {
                        let mine = name.clone();
                        view! {
                            <option value=name.clone()
                                prop:selected=move || catalog.selected.with(|s| s.as_deref() == Some(mine.as_str()))>
                                {name.clone()}
                            </option>
                        }
                    }).collect_view()}
                    {move || catalog.selected.get()
                        .filter(|name| !catalog.active.with(|a| a.contains(name)))
                        .map(|name| view! { <option value=name.clone() prop:selected=true>{name.clone()}" (retired)"</option> })}
                </select>
            </div>
            {move || view! { <CustomPanel editor=catalog.current()/> }}
            <RetiredList catalog busy=Signal::derive(busy)/>
        </Show>
        </section>
    }
}

#[component]
fn RetiredList(catalog: Catalog, busy: Signal<bool>) -> impl IntoView {
    view! {
        <div class="custom-retired">
            <h3>"Retired custom skills"</h3>
            {move || match catalog.lists.get() {
                Lists::Loading => Some(view! { <p role="status">"Loading retired skills…"</p> }),
                Lists::Failed => Some(view! { <p role="status">"Could not refresh retired skills. Use Reload lists above to retry."</p> }),
                Lists::Ready if catalog.retired.with(Vec::is_empty) =>
                    Some(view! { <p role="status">"No retired custom skills."</p> }),
                Lists::Ready => None,
            }}
            <ul aria-label="Retired custom skills">
                {move || catalog.retired.get().into_iter().map(|name| {
                    let target = name.clone();
                    view! { <li><button class="btn-sec" type="button" disabled=busy
                        aria-label=format!("Open retired {name}")
                        on:click=move |_| catalog.select(Some(target.clone()))><bdi>{name.clone()}</bdi></button></li> }
                }).collect_view()}
            </ul>
            <Show when=move || catalog.retired_next.with(Option::is_some)>
                <button class="btn-sec" type="button" on:click=move |_| catalog.more_retired()>"Show more retired skills"</button>
            </Show>
        </div>
    }
}

fn operation_label(op: CustomOperation) -> &'static str {
    match op {
        CustomOperation::Create => "Created",
        CustomOperation::Edit => "Edited",
        CustomOperation::Retire => "Retired",
        CustomOperation::Restore => "Restored",
    }
}

#[component]
fn CustomPanel(editor: Editor) -> impl IntoView {
    let Editor {
        record,
        name,
        description,
        body,
        phase,
        ..
    } = editor;
    let catalog = editor.catalog();
    let field = NodeRef::<leptos::html::Textarea>::new();
    let heading = NodeRef::<leptos::html::H3>::new();
    let creating = move || editor.creating();
    let retired = move || record.with(|r| matches!(r, Load::Ready(s) if s.retired));
    let locked = move || phase.with(Phase::locked);
    let waiting = move || locked() || phase.with(|p| matches!(p, Phase::Previewing));
    let edit = move |signal: RwSignal<String>| {
        move |ev| {
            if !phase.with_untracked(Phase::locked) {
                editor.invalidate();
                signal.set(event_target_value(&ev));
            }
        }
    };
    let name_problem = move || {
        name.with(|n| {
            if n.is_empty() || !creating() {
                None
            } else if !valid_custom_name(n) {
                Some("Use 1 to 64 lowercase letters, digits and single hyphens. Names starting with trawl- are reserved.")
            } else if catalog.taken(n) {
                Some("This name is already in use or retired. Names are never reused.")
            } else {
                None
            }
        })
    };
    let chars = move || description.with(|d| d.chars().count());
    let bytes = move || description.with(String::len) + body.with(String::len);
    let invalid_description =
        move || chars() > SKILL_DESCRIPTION_MAX_CHARS || description.with(|d| d.contains('\0'));
    let invalid_body = move || bytes() > SKILL_MAX_BYTES || body.with(|b| b.contains('\0'));
    let blank =
        move || description.with(|d| d.trim().is_empty()) || body.with(|b| b.trim().is_empty());
    let can_preview = move || {
        !waiting()
            && !blank()
            && !invalid_description()
            && !invalid_body()
            && if creating() {
                valid_custom_name(&name.get()) && name_problem().is_none()
            } else {
                editor.edited()
            }
    };

    view! {
        <div class="skill-columns custom-panel">
            <section>
                <div class="skill-label">
                    <h3 node_ref=heading tabindex="-1" id="custom-current">{move || if creating() {
                        "New custom skill".to_owned()
                    } else {
                        name.get()
                    }}</h3>
                    <span>{move || match record.get() {
                        Load::Ready(s) => view! {
                            <span>
                                {if s.retired { "Retired · " } else { "Active · " }}
                                {operation_label(s.last_change.operation)}" by "<bdi>{s.last_change.actor.name.clone()}</bdi>
                                " ("{s.last_change.actor.prefix.clone()}") · "
                                <When ts=s.last_change.at.clone() mode=WhenMode::Absolute/>
                                " · Revision "{s.revision}
                            </span>
                        }.into_any(),
                        Load::Loading(_) if !creating() => view! { <span>"Loading…"</span> }.into_any(),
                        _ => view! { <span>{move || if editor.edited() { "Unsaved draft" } else { "" }}</span> }.into_any(),
                    }}</span>
                </div>
                {move || match record.get() {
                    Load::Failed(_) if !creating() => Some(view! {
                        <div class="skill-actions">
                            <p role="status">"Could not load this custom skill."</p>
                            <button class="btn-sec" type="button" on:click=move |_| editor.load()>"Retry loading"</button>
                        </div>
                    }.into_any()),
                    Load::Loading(_) if !creating() => Some(view! { <p role="status">"Loading custom skill…"</p> }.into_any()),
                    _ => None,
                }}
                <Show when=move || creating() || record.with(|r| matches!(r, Load::Ready(_)))>
                <p id="custom-expiry">"Unsaved drafts disappear when your session expires or the page reloads."</p>
                <Show when=creating>
                    <label for="custom-name">"Name"</label>
                    <input id="custom-name" type="text" class="custom-input" spellcheck="false" autocomplete="off"
                        autocapitalize="none" maxlength="64" readonly=locked
                        aria-describedby="custom-name-rule" aria-invalid=move || name_problem().is_some().to_string()
                        prop:value=move || name.get() on:input=edit(name)/>
                    <div class="skill-limit" id="custom-name-rule" class:invalid=move || name_problem().is_some()>
                        {move || name_problem().unwrap_or("Lowercase letters, digits and hyphens. Permanent once created.")}
                    </div>
                    <Show when=move || catalog.full()>
                        <p role="status" class="custom-full">"All custom slots are in use. Retire a custom skill before creating another."</p>
                    </Show>
                </Show>
                <Show when=move || !retired() fallback=move || view! {
                    <p>"This skill is hidden from clients. Restore it to make it discoverable under the same name."</p>
                    <Show when=move || catalog.full()>
                        <p role="status" class="custom-full">"All custom slots are in use. Retire another custom skill before restoring this one."</p>
                    </Show>
                    <details>
                        <summary>"Retained content"</summary>
                        <pre tabindex="0" aria-label="Retained description">{move || editor.skill().map(|s| s.description)}</pre>
                        <pre tabindex="0" aria-label="Retained instructions">{move || editor.skill().map(|s| s.body)}</pre>
                    </details>
                    <Show when=move || editor.edited()>
                        <details>
                            <summary>"Your unsaved edit"</summary>
                            <pre tabindex="0">{move || description.get()}"\n\n"{move || body.get()}</pre>
                        </details>
                    </Show>
                }>
                    <label for="custom-description">"Description"</label>
                    <textarea id="custom-description" rows="3" spellcheck="true" readonly=locked
                        aria-describedby="custom-description-limit custom-description-hint"
                        aria-invalid=move || invalid_description().to_string()
                        prop:value=move || description.get() on:input=edit(description)
                        placeholder="Use when a nightly backup fails…"/>
                    <p id="custom-description-hint">"Clients read the description to decide when to use this skill."</p>
                    <div class="skill-limit" id="custom-description-limit" class:invalid=invalid_description>
                        {chars}" / "{SKILL_DESCRIPTION_MAX_CHARS}" characters"
                    </div>
                    <div class="skill-label">
                        <label for="custom-body">"Instructions"</label>
                        <span>{move || if editor.edited() { "Unsaved · " } else { "" }}"Markdown"</span>
                    </div>
                    <textarea id="custom-body" node_ref=field rows="12" spellcheck="false" autocomplete="off"
                        readonly=locked aria-describedby="custom-expiry custom-body-limit custom-audience"
                        aria-invalid=move || invalid_body().to_string()
                        prop:value=move || body.get() on:input=edit(body)
                        placeholder="Write the procedure…"/>
                    <div class="skill-limit" id="custom-body-limit" class:invalid=invalid_body>
                        {bytes}" / "{SKILL_MAX_BYTES}" bytes before frontmatter"
                        {move || (description.with(|d| d.contains('\0')) || body.with(|b| b.contains('\0'))).then_some(" · Remove null characters.")}
                    </div>
                </Show>
                <p id="custom-audience">
                    <strong>"Every key with query access"</strong>" can discover and read published custom skills. Agents may act on them, share them with model providers or keep a copy after retirement. Keep secrets out."
                </p>
                <div class="skill-actions">
                    {move || if creating() {
                        view! { <button type="button" class="btn-pri" disabled=move || !can_preview()
                            on:click=move |_| editor.preview(CustomOperation::Create)>"Preview new skill"</button> }.into_any()
                    } else if retired() {
                        view! { <button type="button" class="btn-pri" disabled=waiting
                            on:click=move |_| editor.preview(CustomOperation::Restore)>"Preview restore"</button> }.into_any()
                    } else {
                        view! {
                            <button type="button" class="btn-pri" disabled=move || !can_preview()
                                on:click=move |_| editor.preview(CustomOperation::Edit)>"Preview changes"</button>
                            <button type="button" class="btn-sec" disabled=waiting
                                on:click=move |_| editor.preview(CustomOperation::Retire)>"Preview retirement"</button>
                        }.into_any()
                    }}
                </div>
                <Feedback editor/>
                <Show when=move || !creating() && !retired() && editor.edited()>
                    <details>
                        <summary>"Current published version"</summary>
                        <pre tabindex="0" aria-label="Published description">{move || editor.skill().map(|s| s.description)}</pre>
                        <pre tabindex="0" aria-label="Published instructions">{move || editor.skill().map(|s| s.body)}</pre>
                    </details>
                </Show>
                </Show>
            </section>
            <section>
                {move || if let Phase::Ready { commit, text } = phase.get() {
                    let op = commit.draft.operation;
                    let name = commit.draft.name.clone();
                    view! { <CustomPreview editor op name text field heading/> }.into_any()
                } else {
                    view! {
                        <div class="skill-label"><h3>"File preview"</h3></div>
                        <p>"Preview shows the exact SKILL.md before anything is published."</p>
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
        <div role="status" class="custom-feedback">
            {move || match phase.get() {
                Phase::Idle | Phase::Ready { .. } => None,
                Phase::Previewing => Some("Preparing preview…".into()),
                Phase::Saving => Some("Saving…".into()),
                Phase::Checking => Some("Checking the recorded revision…".into()),
                Phase::Saved(message) | Phase::Error(message) => Some(message),
                Phase::Unresolved(_) => Some("Could not confirm whether the change was recorded. Your draft is still here.".into()),
            }}
        </div>
        {move || if let Phase::Unresolved(check) = phase.get() {
            Some(view! { <button class="btn-sec" type="button"
                on:click=move |_| editor.check(check.clone())>"Check the revision again"</button> })
        } else { None }}
    }
}

#[component]
fn CustomPreview(
    editor: Editor,
    op: CustomOperation,
    name: String,
    text: String,
    field: NodeRef<leptos::html::Textarea>,
    heading: NodeRef<leptos::html::H3>,
) -> impl IntoView {
    // Return focus while closing the preview. A later response must leave
    // focus wherever the publisher has moved it.
    let return_focus = move |to_field: bool| {
        if to_field && let Some(field) = field.get_untracked() {
            let _ = field.focus();
        } else if let Some(heading) = heading.get_untracked() {
            let _ = heading.focus();
        }
    };
    let preview = NodeRef::<leptos::html::Pre>::new();
    Effect::new(move |_| {
        if let Some(pre) = preview.get() {
            let _ = pre.focus();
        }
    });
    let content = matches!(op, CustomOperation::Create | CustomOperation::Edit);
    let lines = affected_lines(&text);
    let warning = (!lines.is_empty()).then_some("custom-hidden");
    let (title, effect, action) = match op {
        CustomOperation::Create => (
            "New skill preview",
            format!("Create {name} for every key with query access. The name cannot change later."),
            "Create",
        ),
        CustomOperation::Edit => (
            "Change preview",
            format!(
                "Replace the published {name} for every key with query access. Clients may keep the earlier file."
            ),
            "Publish changes",
        ),
        CustomOperation::Retire => (
            "Retirement preview",
            format!(
                "Retire {name}. Clients can no longer discover or read this file, but may keep copies. The name stays reserved for a restore."
            ),
            "Retire",
        ),
        CustomOperation::Restore => (
            "Restore preview",
            format!("Restore {name} with this file for every key with query access."),
            "Restore",
        ),
    };
    let action = if warning.is_some() {
        format!("{action} with hidden characters")
    } else {
        action.to_owned()
    };
    view! {
        <div class="skill-label">
            <h3>{title}</h3>
            <span>"SKILL.md · "{text.len()}" bytes"</span>
        </div>
        <pre tabindex="0" node_ref=preview aria-label="Custom SKILL.md" aria-describedby=warning>{text}</pre>
        {warning.map(|id| view! {
            <p id=id>
                <strong>"Some characters can hide or reorder text."</strong>
                " Review the escaped lines below. The file keeps the original characters."
            </p>
            <pre tabindex="0" aria-label="Affected custom lines" aria-describedby=id>{lines}</pre>
        })}
        <p>{effect}</p>
        <div class="skill-actions">
            <button class=if matches!(op, CustomOperation::Retire) { "btn-danger" } else { "btn-pri" }
                type="button" aria-describedby=warning on:click=move |_| {
                    editor.commit();
                    return_focus(content);
                }>
                {action}
            </button>
            <button class="btn-sec" type="button" on:click=move |_| {
                editor.invalidate();
                return_focus(content);
            }>"Back to editing"</button>
        </div>
    }
}
