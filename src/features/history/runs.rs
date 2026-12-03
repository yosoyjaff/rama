//! The lower half of the side panel, Actions: the repository's GitHub
//! Actions runs.
//!
//! Read-only, like the access it needs: the latest runs, newest first. A run
//! opens in the graph's place as its own graph of jobs; the link opens it on
//! GitHub. The list looks again on its own, often while something is running
//! and rarely when nothing is, and not at all while folded.

use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use gpui_kit::{
    AnyElement, Context, EventEmitter, IntoElement, Render, SharedString, Task, Window, div,
    prelude::*, px,
};

use super::nav::{ROW_INDENT, ROW_INSET, ROW_RADIUS, SECTION_HEIGHT};
use super::run_badge::run_badge;
use crate::git::forge::Hosted;
use crate::git::runs::{self, RunsError, WorkflowRun};
use crate::ui::chrome::EDGE_INSET;
use crate::ui::theme::{Theme, wash};
use crate::ui::tip::tip;
use crate::ui::typography::ui_rems;
use crate::ui::{icons, motion};

/// A run row holds two lines: what it is about, and where it stands.
const RUN_HEIGHT: f32 = 38.0;
const BADGE: f32 = 14.0;

/// How often to look again. GitHub answers sixty anonymous requests an hour,
/// shared with the author photos, so without a token the panel waits longer.
const ACTIVE_EVERY: Duration = Duration::from_secs(10);
const IDLE_EVERY: Duration = Duration::from_secs(60);
const ACTIVE_EVERY_ANONYMOUS: Duration = Duration::from_secs(90);
const IDLE_EVERY_ANONYMOUS: Duration = Duration::from_secs(300);

pub enum RunsPanelEvent {
    /// A run was picked: it opens in the graph's place.
    Open { github: Hosted, run: WorkflowRun },
}

pub struct RunsPanel {
    repo: Option<String>,
    /// `origin` on GitHub; `None` once looked up and not there.
    github: Option<Hosted>,
    resolved: bool,
    open: bool,
    runs: Vec<WorkflowRun>,
    error: Option<RunsError>,
    loaded: bool,
    /// The run on screen in the graph's place, lit in the list.
    selected: Option<u64>,
    poll: Option<Task<()>>,
}

impl EventEmitter<RunsPanelEvent> for RunsPanel {}

impl RunsPanel {
    pub fn new(repo: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            repo,
            github: None,
            resolved: false,
            open: true,
            runs: Vec::new(),
            error: None,
            loaded: false,
            selected: None,
            poll: None,
        };
        panel.watch(cx);
        panel
    }

    pub fn open_repo(&mut self, repo: Option<String>, cx: &mut Context<Self>) {
        if self.repo == repo {
            return;
        }
        self.repo = repo;
        self.github = None;
        self.resolved = false;
        self.runs.clear();
        self.error = None;
        self.loaded = false;
        self.selected = None;
        self.watch(cx);
        cx.notify();
    }

    /// Light the run shown in the graph's place, or none.
    pub fn set_selected(&mut self, run: Option<u64>, cx: &mut Context<Self>) {
        if self.selected != run {
            self.selected = run;
            cx.notify();
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        self.watch(cx);
        cx.notify();
    }

    fn pick(&mut self, run: u64, cx: &mut Context<Self>) {
        let (Some(github), Some(run)) = (
            self.github.clone(),
            self.runs.iter().find(|known| known.id == run).cloned(),
        ) else {
            return;
        };
        self.selected = Some(run.id);
        cx.emit(RunsPanelEvent::Open { github, run });
        cx.notify();
    }

    /// Start looking, every so often, for as long as the panel is open on
    /// this repository. Replacing the task stops the one before.
    fn watch(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        let Some(repo) = self.repo.clone().filter(|_| self.open) else {
            return;
        };
        let known = self.resolved.then(|| self.github.clone());
        self.poll = Some(cx.spawn(async move |this, cx| {
            let github = match known {
                Some(github) => github,
                None => {
                    let github = cx
                        .background_executor()
                        .spawn(async move { runs::github_repo(Path::new(&repo)) })
                        .await;
                    let found = github.clone();
                    let alive = this.update(cx, |panel, cx| {
                        panel.github = found;
                        panel.resolved = true;
                        cx.notify();
                    });
                    if alive.is_err() {
                        return;
                    }
                    github
                }
            };
            let Some(github) = github else {
                return;
            };
            loop {
                let asked = github.clone();
                let (found, signed_in) = cx
                    .background_executor()
                    .spawn(async move { (runs::workflow_runs(&asked), runs::signed_in()) })
                    .await;
                let Ok(wait) = this.update(cx, |panel, cx| panel.take(found, signed_in, cx)) else {
                    return;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// Keep what a look brought back, and say when to look next.
    fn take(
        &mut self,
        found: Result<Vec<WorkflowRun>, RunsError>,
        signed_in: bool,
        cx: &mut Context<Self>,
    ) -> Duration {
        self.loaded = true;
        match found {
            Ok(runs) => {
                self.runs = runs;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
        let active = self.runs.iter().any(|run| run.state.is_active());
        match (signed_in, active) {
            (true, true) => ACTIVE_EVERY,
            (true, false) => IDLE_EVERY,
            (false, true) => ACTIVE_EVERY_ANONYMOUS,
            (false, false) => IDLE_EVERY_ANONYMOUS,
        }
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = "repo-nav-runs";
        let active = self.runs.iter().filter(|run| run.state.is_active()).count();
        div()
            .id(id)
            .flex_none()
            .h(px(SECTION_HEIGHT))
            .mx(px(ROW_INSET))
            .rounded(px(ROW_RADIUS))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(EDGE_INSET - ROW_INSET))
            .cursor_pointer()
            .bg(motion::fade_color(id, wash(0.0), wash(0.06)))
            .on_hover(motion::on_hover_fade(id))
            .on_click(cx.listener(|panel, _, _, cx| panel.toggle(cx)))
            .child(
                icons::icon(if self.open {
                    icons::ALT_ARROW_DOWN
                } else {
                    icons::ALT_ARROW_RIGHT
                })
                .size(px(11.0))
                .text_color(theme.text_faint),
            )
            .child(
                icons::icon(icons::GITHUB)
                    .size(px(13.0))
                    .text_color(theme.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_rems(10.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted)
                    .child("ACTIONS"),
            )
            .when(active > 0, |header| {
                header.child(
                    div()
                        .flex_none()
                        .text_size(ui_rems(10.0))
                        .text_color(theme.runs.running)
                        .child(SharedString::from(format!("{active} running"))),
                )
            })
            .into_any_element()
    }

    fn render_hint(text: &'static str, theme: &Theme) -> AnyElement {
        div()
            .pl(px(ROW_INDENT))
            .pr(px(EDGE_INSET))
            .py(px(5.0))
            .text_size(ui_rems(10.5))
            .text_color(theme.text_faint.opacity(0.8))
            .child(text)
            .into_any_element()
    }

    fn render_run(&self, run: &WorkflowRun, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = Utc::now();
        let id = SharedString::from(format!("repo-nav-run-{}", run.id));
        let selected = self.selected == Some(run.id);
        let mut detail = format!("{} #{}", run.workflow, run.number);
        if let Some(branch) = &run.branch {
            detail.push_str(&format!(" · {branch}"));
        }
        if let Some(duration) = run.duration(now) {
            detail.push_str(&format!(" · {}", runs::short_duration(duration)));
        }
        if let Some(started) = run.started {
            let ago = crate::features::welcome::relative_time(started.timestamp(), now.timestamp());
            detail.push_str(&format!(" · {ago}"));
        }
        let title = match run.title.is_empty() {
            true => run.workflow.clone(),
            false => run.title.clone(),
        };
        let run_id = run.id;
        let url = run.url.clone();
        let link = SharedString::from(format!("repo-nav-run-link-{}", run.id));
        div()
            .id(id.clone())
            .h(px(RUN_HEIGHT))
            .mx(px(ROW_INSET))
            .rounded(px(ROW_RADIUS))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .pl(px(EDGE_INSET - ROW_INSET + 4.0))
            .pr(px(EDGE_INSET - ROW_INSET))
            .cursor_pointer()
            .bg(match selected {
                true => wash(0.10),
                false => motion::fade_color(&id, wash(0.0), wash(0.07)),
            })
            .on_hover(motion::on_hover_fade(&id))
            .tooltip(tip(format!("{} · {}", run.state.label(), title)))
            .on_click(cx.listener(move |panel, _, _, cx| panel.pick(run_id, cx)))
            .child(run_badge("state", run.state, BADGE, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(ui_rems(11.0))
                            .text_color(theme.text)
                            .when(selected, |title| {
                                title.font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            })
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(ui_rems(10.0))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(detail)),
                    ),
            )
            .child(
                div()
                    .id(link.clone())
                    .flex_none()
                    .size(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .bg(motion::fade_color(&link, wash(0.0), wash(0.10)))
                    .on_hover(motion::on_hover_fade(&link))
                    .tooltip(tip("Open on GitHub"))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                    .child(
                        icons::icon(icons::LINK_SQUARE_02)
                            .size(px(12.0))
                            .text_color(theme.text_faint),
                    ),
            )
            .into_any_element()
    }
}

impl Render for RunsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let header = self.render_header(&theme, cx);
        let body = self.open.then(|| {
            let content: Vec<AnyElement> = if self.repo.is_none() {
                vec![]
            } else if !self.resolved {
                vec![Self::render_hint("Looking…", &theme)]
            } else if self.github.is_none() {
                vec![Self::render_hint("Origin is not on GitHub", &theme)]
            } else if let (Some(error), true) = (self.error, self.runs.is_empty()) {
                vec![Self::render_hint(error.message(), &theme)]
            } else if !self.loaded {
                vec![Self::render_hint("Loading runs…", &theme)]
            } else if self.runs.is_empty() {
                vec![Self::render_hint("No runs yet", &theme)]
            } else {
                self.runs
                    .iter()
                    .map(|run| self.render_run(run, &theme, cx))
                    .collect()
            };
            div()
                .id("repo-nav-runs-list")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .pb(px(6.0))
                .children(content)
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border.opacity(0.6))
            .pt(px(4.0))
            // Open, it takes half the panel; folded, only its header.
            .map(|panel| match self.open {
                true => panel.flex_1().min_h_0(),
                false => panel.flex_none().pb(px(4.0)),
            })
            .child(header)
            .children(body)
    }
}
