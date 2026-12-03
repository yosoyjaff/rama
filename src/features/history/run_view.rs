//! One GitHub Actions run, in the graph's place, laid out the way GitHub
//! lays out a run: its jobs down a sidebar, and beside them either the
//! summary — where it stands, the graph of its jobs, its annotations — or one
//! job's steps, each opening into its log.
//!
//! Read-only, like the panel it is opened from. It looks again on its own
//! while the run is going and stops once it is done.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use gpui_kit::{
    AnyElement, Bounds, Context, EventEmitter, Hsla, IntoElement, PathBuilder, Pixels, Render,
    SharedString, Task, Window, canvas, div, point, prelude::*, px,
};

use super::run_badge::{note_badge, run_badge};
use crate::git::forge::Hosted;
use crate::git::runs::{
    self, Annotation, Job, JobGroup, LineKind, LogLine, Plan, RunState, RunsError, WorkflowRun,
};
use crate::ui::chrome::{CONTROL_RADIUS, CONTROL_SIZE};
use crate::ui::theme::{Theme, wash};
use crate::ui::tip::tip;
use crate::ui::typography::ui_rems;
use crate::ui::{icons, motion};

const HEADER_HEIGHT: f32 = 52.0;
const SIDEBAR_WIDTH: f32 = 240.0;
const SIDEBAR_ROW: f32 = 32.0;
const PAGE_PAD: f32 = 20.0;
const CARD_PAD: f32 = 20.0;
const CARD_RADIUS: f32 = 8.0;
const CARD_GAP: f32 = 16.0;

/// The graph's boxes, and the room around them.
const BOX_WIDTH: f32 = 260.0;
const JOB_HEIGHT: f32 = 46.0;
/// A matrix: its name on a tab above the box, then the box.
const MATRIX_TAB: f32 = 24.0;
const MATRIX_FOLDED: f32 = 76.0;
const MATRIX_LEG: f32 = 44.0;
const MATRIX_PAD: f32 = 8.0;
const MATRIX_TOGGLE: f32 = 28.0;
const COLUMN_GAP: f32 = 64.0;
const ROW_GAP: f32 = 20.0;
const GRAPH_PAD: f32 = 4.0;
const EDGE: f32 = 1.5;
const EDGE_DOT: f32 = 7.0;

const BADGE: f32 = 16.0;
const STEP_ROW: f32 = 38.0;
const LOG_ROW: f32 = 20.0;
const LOG_NUMBER: f32 = 44.0;
/// The most log lines one step draws; past it, GitHub has the rest.
const LOG_LINES_SHOWN: usize = 5000;

/// How often to look again while the run is going.
const RUNNING_EVERY: Duration = Duration::from_secs(5);
const RUNNING_EVERY_ANONYMOUS: Duration = Duration::from_secs(60);

pub enum RunViewEvent {
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Summary,
    Job(u64),
    WorkflowFile,
}

/// A job's log, cut into its steps.
enum Log {
    Loading,
    Ready(Vec<Vec<LogLine>>),
    Failed(RunsError),
}

/// What one look brought back.
struct Look {
    run: Result<WorkflowRun, RunsError>,
    jobs: Result<Vec<Job>, RunsError>,
    /// The workflow file, read once: `Some(None)` when it could not be.
    file: Option<Option<String>>,
    annotations: Option<Vec<Annotation>>,
    signed_in: bool,
}

pub struct RunView {
    repo: String,
    github: Hosted,
    run: WorkflowRun,
    jobs: Vec<Job>,
    file: Option<Option<String>>,
    plan: Option<Plan>,
    groups: Vec<JobGroup>,
    annotations: Option<Vec<Annotation>>,
    loaded: bool,
    error: Option<RunsError>,
    page: Page,
    /// Matrices shown the other way from how they start.
    flipped: HashSet<String>,
    /// Steps opened into their logs, by job and step number.
    open_steps: HashSet<(u64, u64)>,
    /// Folded blocks of a log opened, by job, step and line.
    open_groups: HashSet<(u64, u64, usize)>,
    logs: HashMap<u64, Log>,
    poll: Option<Task<()>>,
    log_tasks: HashMap<u64, Task<()>>,
}

impl EventEmitter<RunViewEvent> for RunView {}

impl RunView {
    pub fn new(repo: String, github: Hosted, run: WorkflowRun, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            repo,
            github,
            run,
            jobs: Vec::new(),
            file: None,
            plan: None,
            groups: Vec::new(),
            annotations: None,
            loaded: false,
            error: None,
            page: Page::Summary,
            flipped: HashSet::new(),
            open_steps: HashSet::new(),
            open_groups: HashSet::new(),
            logs: HashMap::new(),
            poll: None,
            log_tasks: HashMap::new(),
        };
        view.watch(cx);
        view
    }

    pub fn run_id(&self) -> u64 {
        self.run.id
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let (repo, github, id) = (self.repo.clone(), self.github.clone(), self.run.id);
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((has_file, has_notes)) = this.update(cx, |view, _| {
                    (view.file.is_some(), view.annotations.is_some())
                }) else {
                    return;
                };
                let (repo, github) = (repo.clone(), github.clone());
                let look = cx
                    .background_executor()
                    .spawn(async move {
                        let run = runs::workflow_run(&github, id);
                        let jobs = runs::run_jobs(&github, id);
                        let file = match (&run, has_file) {
                            (Ok(run), false) => {
                                Some(runs::workflow_file(Path::new(&repo), &github, run))
                            }
                            _ => None,
                        };
                        // Notes are read once the run is over: they are
                        // written as jobs end.
                        let settled = matches!(&run, Ok(run) if !run.state.is_active());
                        let annotations = match (&jobs, settled && !has_notes) {
                            (Ok(jobs), true) => Some(runs::annotations(&github, jobs)),
                            _ => None,
                        };
                        Look {
                            run,
                            jobs,
                            file,
                            annotations,
                            signed_in: runs::signed_in(),
                        }
                    })
                    .await;
                let Ok(next) = this.update(cx, |view, cx| view.take(look, cx)) else {
                    return;
                };
                let Some(wait) = next else {
                    return;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// Keep what a look brought back; when to look again, or `None` once
    /// the run is over and everything about it is read.
    fn take(&mut self, look: Look, cx: &mut Context<Self>) -> Option<Duration> {
        self.loaded = true;
        self.error = None;
        match look.run {
            Ok(run) => self.run = run,
            Err(error) => self.error = Some(error),
        }
        match look.jobs {
            Ok(jobs) => self.jobs = jobs,
            Err(error) => self.error = Some(error),
        }
        if let Some(file) = look.file {
            self.plan = file.as_deref().and_then(Plan::parse);
            self.file = Some(file);
        }
        if look.annotations.is_some() {
            self.annotations = look.annotations;
        }
        self.groups = runs::group_jobs(self.plan.as_ref(), &self.jobs);
        cx.notify();
        let going = self.run.state.is_active() || self.jobs.iter().any(|job| job.state.is_active());
        let unread = self.error.is_some() || self.file.is_none() || self.annotations.is_none();
        (going || unread).then_some(match look.signed_in {
            true => RUNNING_EVERY,
            false => RUNNING_EVERY_ANONYMOUS,
        })
    }

    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    /// A matrix starts open when one of its legs did not go well, the way
    /// GitHub shows it, and folded otherwise.
    fn matrix_open(&self, group: &JobGroup) -> bool {
        let troubled = group
            .jobs
            .iter()
            .any(|job| !matches!(job.state, RunState::Success | RunState::Skipped));
        troubled != self.flipped.contains(&group.key)
    }

    fn flip_matrix(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.flipped.remove(&key) {
            self.flipped.insert(key);
        }
        cx.notify();
    }

    fn toggle_step(&mut self, job: u64, step: u64, cx: &mut Context<Self>) {
        if !self.open_steps.remove(&(job, step)) {
            self.open_steps.insert((job, step));
            self.load_log(job, cx);
        }
        cx.notify();
    }

    fn toggle_group(&mut self, at: (u64, u64, usize), cx: &mut Context<Self>) {
        if !self.open_groups.remove(&at) {
            self.open_groups.insert(at);
        }
        cx.notify();
    }

    /// A finished job's log, read once. A job still going has none yet.
    fn load_log(&mut self, job: u64, cx: &mut Context<Self>) {
        let Some(steps) = self
            .jobs
            .iter()
            .find(|known| known.id == job && !known.state.is_active())
            .map(|known| known.steps.clone())
        else {
            return;
        };
        if matches!(self.logs.get(&job), Some(Log::Loading | Log::Ready(_))) {
            return;
        }
        self.logs.insert(job, Log::Loading);
        let github = self.github.clone();
        let task = cx.spawn(async move |this, cx| {
            let log = cx
                .background_executor()
                .spawn(async move {
                    runs::job_log(&github, job).map(|log| runs::step_logs(&log, &steps))
                })
                .await;
            this.update(cx, |view, cx| {
                view.log_tasks.remove(&job);
                view.logs.insert(
                    job,
                    match log {
                        Ok(steps) => Log::Ready(steps),
                        Err(error) => Log::Failed(error),
                    },
                );
                cx.notify();
            })
            .ok();
        });
        self.log_tasks.insert(job, task);
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let run = &self.run;
        let title = match run.title.is_empty() {
            true => run.workflow.clone(),
            false => run.title.clone(),
        };
        let url = run.url.clone();
        div()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .px(px(PAGE_PAD))
            .border_b_1()
            .border_color(crate::ui::theme::hairline(0.06))
            .child(run_badge("run-view-state", run.state, 20.0, theme))
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .truncate()
                    .text_size(ui_rems(15.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(ui_rems(15.0))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(format!("#{}", run.number))),
            )
            .child(div().flex_1())
            .child(
                header_button(
                    "run-view-open",
                    icons::LINK_SQUARE_02,
                    "Open on GitHub",
                    theme,
                )
                .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .child(
                header_button("run-view-close", icons::CANCEL_01, "Close the run", theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RunViewEvent::Close))),
            )
            .into_any_element()
    }

    fn render_sidebar_item(
        &self,
        id: SharedString,
        page: Page,
        lead: AnyElement,
        label: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.page == page;
        div()
            .id(id.clone())
            .relative()
            .h(px(SIDEBAR_ROW))
            .mx(px(8.0))
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .cursor_pointer()
            .bg(match on {
                true => wash(0.08),
                false => motion::fade_color(&id, wash(0.0), wash(0.05)),
            })
            .on_hover(motion::on_hover_fade(&id))
            .on_click(cx.listener(move |view, _, _, cx| view.show(page, cx)))
            .child(lead)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_rems(12.0))
                    .text_color(match on {
                        true => theme.text,
                        false => theme.text_muted,
                    })
                    .when(on, |label| {
                        label.font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    })
                    .child(SharedString::from(label)),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let glyph = |name: &'static str| {
            icons::icon(name)
                .size(px(15.0))
                .text_color(theme.text_muted)
                .into_any_element()
        };
        let heading = |text: &'static str| {
            div()
                .px(px(18.0))
                .pt(px(12.0))
                .pb(px(6.0))
                .text_size(ui_rems(10.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme.text_faint)
                .child(text)
        };
        let jobs: Vec<AnyElement> = self
            .jobs
            .iter()
            .map(|job| {
                self.render_sidebar_item(
                    SharedString::from(format!("run-view-side-{}", job.id)),
                    Page::Job(job.id),
                    run_badge("badge", job.state, BADGE, theme),
                    job.name.clone(),
                    theme,
                    cx,
                )
            })
            .collect();
        let summary = self.render_sidebar_item(
            "run-view-summary".into(),
            Page::Summary,
            glyph(icons::HOME_01),
            "Summary".into(),
            theme,
            cx,
        );
        let file = self.render_sidebar_item(
            "run-view-file".into(),
            Page::WorkflowFile,
            glyph(icons::DOCUMENT),
            "Workflow file".into(),
            theme,
            cx,
        );
        div()
            .id("run-view-sidebar")
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .py(px(12.0))
            .child(summary)
            .child(heading("All jobs"))
            .children(jobs)
            .child(div().mx(px(8.0)).my(px(8.0)).h(px(1.0)).bg(theme.border))
            .child(heading("Run details"))
            .child(file)
            .into_any_element()
    }

    fn render_summary(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let run = &self.run;
        let now = Utc::now();
        let triggered = match run.attempt > 1 {
            true => "Re-run triggered".to_string(),
            false => format!("Triggered via {}", run.event.replace('_', " ")),
        };
        let ago = run
            .started
            .map(|at| crate::features::welcome::relative_time(at.timestamp(), now.timestamp()))
            .unwrap_or_default();
        let fact = |label: String, value: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(ui_rems(11.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(label)),
                )
                .child(value)
        };
        let big = |text: String| {
            div()
                .text_size(ui_rems(14.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(SharedString::from(text))
                .into_any_element()
        };
        let who = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(ui_rems(12.5))
            .children(run.actor.clone().map(|actor| {
                div()
                    .text_color(theme.text)
                    .child(SharedString::from(actor))
            }))
            .when(!run.head_sha.is_empty(), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            icons::icon(icons::GIT_COMMIT)
                                .size(px(13.0))
                                .text_color(theme.text_faint),
                        )
                        .child(
                            div()
                                .font_family(theme.font_mono.clone())
                                .text_size(ui_rems(11.5))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(
                                    run.head_sha.chars().take(7).collect::<String>(),
                                )),
                        ),
                )
            })
            .children(run.branch.clone().map(|branch| {
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(5.0))
                    .bg(theme.accent.opacity(0.14))
                    .font_family(theme.font_mono.clone())
                    .text_size(ui_rems(11.0))
                    .text_color(theme.accent)
                    .child(SharedString::from(branch))
            }));
        let facts = card(theme)
            .flex()
            .flex_row()
            .gap(px(56.0))
            .child(fact(format!("{triggered} {ago}"), who.into_any_element()))
            .child(fact("Status".into(), big(run.state.label().to_string())))
            .child(fact(
                "Total duration".into(),
                big(run
                    .duration(now)
                    .map(runs::short_duration)
                    .unwrap_or_else(|| "–".into())),
            ));

        let file_name = run
            .path
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&run.workflow)
            .to_string();
        let jobs = match self.groups.is_empty() {
            true => div()
                .py(px(24.0))
                .text_size(ui_rems(12.0))
                .text_color(theme.text_faint)
                .child(match (self.loaded, self.error) {
                    (_, Some(error)) => error.message(),
                    (false, _) => "Loading jobs…",
                    (true, None) => "No jobs",
                })
                .into_any_element(),
            false => self.render_graph(theme, cx),
        };
        let graph = card(theme)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(ui_rems(14.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from(file_name)),
            )
            .child(
                div()
                    .text_size(ui_rems(11.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(format!("on: {}", run.event))),
            )
            .child(div().pt(px(24.0)).child(jobs));

        let mut cards = vec![facts.into_any_element(), graph.into_any_element()];
        if let Some(notes) = self.annotations.as_ref().filter(|notes| !notes.is_empty()) {
            cards.push(render_annotations(notes, theme));
        }
        cards
    }

    fn render_graph(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open: Vec<bool> = self
            .groups
            .iter()
            .map(|group| group.is_matrix() && self.matrix_open(group))
            .collect();
        let layout = Layout::of(&self.groups, &open);
        let edge_color = theme.text_faint.opacity(0.5);
        let edges = layout.edges.clone();
        let lines = canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                if edges.is_empty() {
                    return;
                }
                let mut builder = PathBuilder::stroke(px(EDGE));
                let at =
                    |(x, y): (f32, f32)| point(bounds.origin.x + px(x), bounds.origin.y + px(y));
                for &(from, to) in &edges {
                    let bend = (to.0 - from.0) / 2.0;
                    builder.move_to(at(from));
                    builder.cubic_bezier_to(
                        at(to),
                        at((from.0 + bend, from.1)),
                        at((to.0 - bend, to.1)),
                    );
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, edge_color);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let dots = layout
            .edges
            .iter()
            .flat_map(|&(from, to)| [from, to])
            .map(|(x, y)| {
                div()
                    .absolute()
                    .left(px(x - EDGE_DOT / 2.0))
                    .top(px(y - EDGE_DOT / 2.0))
                    .size(px(EDGE_DOT))
                    .rounded_full()
                    .bg(theme.surface)
                    .border_1()
                    .border_color(edge_color)
            });
        let boxes: Vec<AnyElement> = self
            .groups
            .iter()
            .zip(&layout.boxes)
            .zip(&open)
            .map(|((group, &(x, y, height)), &open)| {
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(BOX_WIDTH))
                    .h(px(height))
                    .child(match group.is_matrix() {
                        true => self.render_matrix(group, open, theme, cx),
                        false => self.render_job_box(&group.jobs[0], theme, cx),
                    })
                    .into_any_element()
            })
            .collect();
        div()
            .id("run-view-graph")
            .w_full()
            .overflow_x_scroll()
            .child(
                div()
                    .relative()
                    .w(px(layout.width))
                    .h(px(layout.height))
                    .child(lines)
                    .children(dots)
                    .children(boxes),
            )
            .into_any_element()
    }

    /// A job in the graph: its badge, its name and how long it took.
    fn render_job_row(
        &self,
        job: &Job,
        height: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = SharedString::from(format!("run-view-box-{}", job.id));
        let job_id = job.id;
        div()
            .id(id.clone())
            .h(px(height))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .cursor_pointer()
            .bg(motion::fade_color(&id, wash(0.0), wash(0.06)))
            .on_hover(motion::on_hover_fade(&id))
            .tooltip(tip(format!("{} · {}", job.state.label(), job.name)))
            .on_click(cx.listener(move |view, _, _, cx| view.show(Page::Job(job_id), cx)))
            .child(run_badge("badge", job.state, BADGE, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_rems(12.5))
                    .text_color(theme.text)
                    .child(SharedString::from(job.name.clone())),
            )
            .children(job.started.and(job.duration(Utc::now())).map(|duration| {
                div()
                    .flex_none()
                    .text_size(ui_rems(10.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(runs::short_duration(duration)))
            }))
            .into_any_element()
    }

    fn render_job_box(&self, job: &Job, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .size_full()
            .rounded(px(CARD_RADIUS))
            .bg(theme.surface_raised.opacity(0.5))
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .flex_col()
            .justify_center()
            .child(self.render_job_row(job, JOB_HEIGHT - 2.0, theme, cx))
            .into_any_element()
    }

    /// A matrix: its name on a tab, and under it either a count of its legs
    /// or every leg.
    fn render_matrix(
        &self,
        group: &JobGroup,
        open: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = group.key.clone();
        let accent = theme.accent;
        let toggle = div()
            .id(SharedString::from(format!("run-view-matrix-{}", group.key)))
            .flex_none()
            .text_size(ui_rems(11.0))
            .text_color(theme.text_faint)
            .cursor_pointer()
            .hover(move |style| style.text_color(accent))
            .on_click(cx.listener(move |view, _, _, cx| view.flip_matrix(key.clone(), cx)))
            .child(match open {
                true => "Show fewer jobs",
                false => "Show all jobs",
            });
        let body = match open {
            true => div()
                .flex()
                .flex_col()
                .p(px(MATRIX_PAD))
                .children(
                    group
                        .jobs
                        .iter()
                        .map(|job| self.render_job_row(job, MATRIX_LEG, theme, cx))
                        .collect::<Vec<_>>(),
                )
                .child(
                    div()
                        .h(px(MATRIX_TOGGLE))
                        .flex()
                        .items_center()
                        .px(px(12.0))
                        .child(toggle),
                ),
            false => div()
                .h(px(MATRIX_FOLDED))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(6.0))
                .px(px(20.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(run_badge(
                            SharedString::from(format!("run-view-matrix-badge-{}", group.key)),
                            group.state(),
                            BADGE,
                            theme,
                        ))
                        .child(
                            div()
                                .text_size(ui_rems(12.5))
                                .text_color(theme.text)
                                .child(SharedString::from(group.summary())),
                        ),
                )
                .child(toggle),
        };
        let fill = theme.surface_raised.opacity(0.5);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().h(px(MATRIX_TAB)).flex_none().flex().child(
                    div()
                        .flex()
                        .items_center()
                        .px(px(12.0))
                        .rounded_t(px(CARD_RADIUS))
                        .bg(fill)
                        .border_1()
                        .border_b_0()
                        .border_color(theme.border_strong)
                        .text_size(ui_rems(11.0))
                        .text_color(theme.text)
                        .child(SharedString::from(format!("Matrix: {}", group.label))),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .rounded_b(px(CARD_RADIUS))
                    .rounded_tr(px(CARD_RADIUS))
                    .bg(fill)
                    .border_1()
                    .border_color(theme.border_strong)
                    .child(body),
            )
            .into_any_element()
    }

    fn render_job_page(&self, job: &Job, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = Utc::now();
        let mut said = job.state.verb().to_string();
        if let Some(at) = job.completed.or(job.started) {
            said.push(' ');
            said.push_str(&crate::features::welcome::relative_time(
                at.timestamp(),
                now.timestamp(),
            ));
        }
        if let Some(duration) = job.started.and(job.duration(now)) {
            said.push_str(&format!(" in {}", runs::short_duration(duration)));
        }
        let url = job.url.clone();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(CARD_PAD))
            .py(px(16.0))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(ui_rems(15.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme.accent)
                            .child(SharedString::from(job.name.clone())),
                    )
                    .child(
                        div()
                            .text_size(ui_rems(11.5))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(said)),
                    ),
            )
            .children(url.map(|url| {
                header_button(
                    "run-view-job-open",
                    icons::LINK_SQUARE_02,
                    "Open the job on GitHub",
                    theme,
                )
                .on_click(move |_, _, cx| cx.open_url(&url))
            }));
        let steps: Vec<AnyElement> = match job.steps.is_empty() {
            true => vec![
                div()
                    .px(px(CARD_PAD))
                    .py(px(16.0))
                    .text_size(ui_rems(12.0))
                    .text_color(theme.text_faint)
                    .child(match job.state {
                        RunState::Queued => "Waiting for a runner",
                        _ => "This job ran no steps",
                    })
                    .into_any_element(),
            ],
            false => (0..job.steps.len())
                .map(|index| self.render_step(job, index, theme, cx))
                .collect(),
        };
        card_frame(theme)
            .child(header)
            .child(div().p(px(8.0)).flex().flex_col().children(steps))
            .into_any_element()
    }

    fn render_step(
        &self,
        job: &Job,
        index: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = &job.steps[index];
        let open = self.open_steps.contains(&(job.id, step.number));
        let id = SharedString::from(format!("run-view-step-{}-{}", job.id, step.number));
        let (job_id, number) = (job.id, step.number);
        let skipped = step.state == RunState::Skipped;
        let row = div()
            .id(id.clone())
            .h(px(STEP_ROW))
            .flex_none()
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .px(px(10.0))
            .cursor_pointer()
            .bg(match open {
                true => wash(0.08),
                false => motion::fade_color(&id, wash(0.0), wash(0.05)),
            })
            .on_hover(motion::on_hover_fade(&id))
            .on_click(cx.listener(move |view, _, _, cx| view.toggle_step(job_id, number, cx)))
            .child(
                icons::icon(match open {
                    true => icons::ALT_ARROW_DOWN,
                    false => icons::ALT_ARROW_RIGHT,
                })
                .size(px(12.0))
                .text_color(theme.text_faint),
            )
            .child(run_badge("badge", step.state, BADGE, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_rems(12.5))
                    .text_color(match (open, skipped) {
                        (_, true) => theme.text_faint,
                        (true, _) => theme.text,
                        (false, _) => theme.text_muted,
                    })
                    .child(SharedString::from(step.name.clone())),
            )
            .children(step.duration().map(|duration| {
                div()
                    .flex_none()
                    .font_family(theme.font_mono.clone())
                    .text_size(ui_rems(10.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(runs::short_duration(duration)))
            }));
        let log = open.then(|| self.render_log(job, index, theme, cx));
        div()
            .flex()
            .flex_col()
            .child(row)
            .children(log)
            .into_any_element()
    }

    fn render_log(
        &self,
        job: &Job,
        index: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = |text: String| {
            div()
                .pl(px(LOG_NUMBER + 20.0))
                .py(px(8.0))
                .text_size(ui_rems(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from(text))
                .into_any_element()
        };
        if job.state.is_active() {
            return note("The log shows once the job has finished.".into());
        }
        let lines = match self.logs.get(&job.id) {
            None | Some(Log::Loading) => return note("Loading the log…".into()),
            Some(Log::Failed(error)) => return note(error.message().into()),
            Some(Log::Ready(steps)) => match steps.get(index) {
                Some(lines) => lines,
                None => return note("No output".into()),
            },
        };
        if lines.is_empty() {
            return note("No output".into());
        }
        let step = job.steps[index].number;
        let mut rows = Vec::new();
        let mut number = 0;
        let mut hidden = false;
        for (at, line) in lines.iter().enumerate() {
            if line.kind == LineKind::EndGroup {
                hidden = false;
                continue;
            }
            number += 1;
            if hidden {
                continue;
            }
            if rows.len() >= LOG_LINES_SHOWN {
                rows.push(note(format!(
                    "{} more lines; the whole log is on GitHub.",
                    lines.len() - at
                )));
                break;
            }
            let group_open = self.open_groups.contains(&(job.id, step, at));
            if line.kind == LineKind::Group {
                hidden = !group_open;
            }
            rows.push(self.render_log_line(
                line,
                number,
                (job.id, step, at),
                group_open,
                theme,
                cx,
            ));
        }
        div()
            .py(px(6.0))
            .flex()
            .flex_col()
            .font_family(theme.font_mono.clone())
            .children(rows)
            .into_any_element()
    }

    fn render_log_line(
        &self,
        line: &LogLine,
        number: usize,
        at: (u64, u64, usize),
        group_open: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (color, lead): (Hsla, &str) = match line.kind {
            LineKind::Group => (theme.text, if group_open { "▾ " } else { "▸ " }),
            LineKind::Command => (theme.accent, ""),
            LineKind::Error => (theme.runs.failure, "Error: "),
            LineKind::Warning => (theme.runs.running, "Warning: "),
            LineKind::Notice => (theme.text_muted, "Notice: "),
            LineKind::Plain | LineKind::EndGroup => (theme.text_muted, ""),
        };
        let row = div()
            .min_h(px(LOG_ROW))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(16.0))
            .px(px(10.0))
            .text_size(ui_rems(11.0))
            .child(
                div()
                    .w(px(LOG_NUMBER))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .text_color(theme.text_faint)
                    .child(SharedString::from(number.to_string())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(color)
                    .child(SharedString::from(format!("{lead}{}", line.text))),
            );
        match line.kind {
            LineKind::Group => row
                .id(SharedString::from(format!(
                    "run-view-log-{}-{}-{}",
                    at.0, at.1, at.2
                )))
                .cursor_pointer()
                .rounded(px(4.0))
                .hover(|style| style.bg(wash(0.05)))
                .on_click(cx.listener(move |view, _, _, cx| view.toggle_group(at, cx)))
                .into_any_element(),
            _ => row.into_any_element(),
        }
    }

    fn render_workflow_file(&self, theme: &Theme) -> AnyElement {
        let text = match &self.file {
            None => None,
            Some(None) => None,
            Some(Some(text)) => Some(text),
        };
        let message = match self.file {
            None => "Loading…",
            _ => "The workflow file could not be read.",
        };
        let lines: Vec<&str> = text.map(|text| text.lines().collect()).unwrap_or_default();
        let document = crate::features::diff::highlight::highlight_document(
            &self.run.path,
            lines.iter().copied(),
        );
        let mono = gpui_kit::font(theme.font_mono.clone());
        let rows: Vec<AnyElement> = match text {
            None => vec![
                div()
                    .px(px(CARD_PAD))
                    .text_color(theme.text_faint)
                    .child(message)
                    .into_any_element(),
            ],
            Some(_) => lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    let line = line.replace('\t', "    ");
                    let spans = document
                        .as_ref()
                        .and_then(|document| document.lines.get(index))
                        .map_or(&[][..], Vec::as_slice);
                    let runs =
                        crate::features::diff::highlight::runs_for_line(&line, spans, &mono, theme);
                    div()
                        .min_h(px(LOG_ROW))
                        .flex()
                        .flex_row()
                        .gap(px(16.0))
                        .px(px(10.0))
                        .child(
                            div()
                                .w(px(LOG_NUMBER))
                                .flex_none()
                                .flex()
                                .justify_end()
                                .text_color(theme.text_faint)
                                .child(SharedString::from((index + 1).to_string())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .child(gpui_kit::StyledText::new(line).with_runs(runs)),
                        )
                        .into_any_element()
                })
                .collect(),
        };
        card_frame(theme)
            .child(
                div()
                    .px(px(CARD_PAD))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .font_family(theme.font_mono.clone())
                    .text_size(ui_rems(12.0))
                    .text_color(theme.text)
                    .child(SharedString::from(self.run.path.clone())),
            )
            .child(
                div()
                    .id("run-view-file-lines")
                    .py(px(10.0))
                    .flex()
                    .flex_col()
                    .overflow_x_scroll()
                    .font_family(theme.font_mono.clone())
                    .text_size(ui_rems(11.0))
                    .children(rows),
            )
            .into_any_element()
    }
}

/// The annotations card: what the jobs said, errors first.
fn render_annotations(notes: &[Annotation], theme: &Theme) -> AnyElement {
    let rows = notes.iter().enumerate().map(|(index, note)| {
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(12.0))
            .px(px(CARD_PAD))
            .py(px(12.0))
            .when(index > 0, |row| row.border_t_1().border_color(theme.border))
            .child(
                div()
                    .pt(px(2.0))
                    .child(note_badge(note.level, BADGE, theme)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(ui_rems(12.5))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(match note.title.is_empty() {
                                true => note.job.clone(),
                                false => format!("{}: {}", note.job, note.title),
                            })),
                    )
                    .child(
                        div()
                            .font_family(theme.font_mono.clone())
                            .text_size(ui_rems(11.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(note.message.clone())),
                    ),
            )
    });
    card_frame(theme)
        .child(
            div()
                .px(px(CARD_PAD))
                .pt(px(18.0))
                .pb(px(10.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(ui_rems(14.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("Annotations"),
                )
                .child(
                    div()
                        .text_size(ui_rems(11.5))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(runs::annotation_count(notes))),
                ),
        )
        .children(rows)
        .into_any_element()
}

/// A card with room inside it.
fn card(theme: &Theme) -> gpui_kit::Div {
    card_frame(theme).p(px(CARD_PAD))
}

/// A card's edge and fill, for content that sets its own room.
fn card_frame(theme: &Theme) -> gpui_kit::Div {
    div()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(theme.surface)
        .border_1()
        .border_color(theme.border_strong)
        .overflow_hidden()
}

/// Where every box goes, and the lines between them, in the graph's own
/// coordinates. Fixed sizes, so nothing has to be measured first.
struct Layout {
    /// Per group: left, top, height.
    boxes: Vec<(f32, f32, f32)>,
    /// From a group's right edge to the left edge of one waiting for it.
    edges: Vec<((f32, f32), (f32, f32))>,
    width: f32,
    height: f32,
}

impl Layout {
    /// `open` says, per group, whether a matrix shows every leg.
    fn of(groups: &[JobGroup], open: &[bool]) -> Self {
        let columns = groups
            .iter()
            .map(|group| group.stage + 1)
            .max()
            .unwrap_or(1);
        let mut tops = vec![GRAPH_PAD; columns];
        let boxes: Vec<(f32, f32, f32)> = groups
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let open = open.get(index).copied().unwrap_or(false);
                let height = match (group.is_matrix(), open) {
                    (false, _) => JOB_HEIGHT,
                    (true, false) => MATRIX_TAB + MATRIX_FOLDED,
                    (true, true) => {
                        MATRIX_TAB
                            + MATRIX_PAD * 2.0
                            + group.jobs.len() as f32 * MATRIX_LEG
                            + MATRIX_TOGGLE
                    }
                };
                let x = GRAPH_PAD + group.stage as f32 * (BOX_WIDTH + COLUMN_GAP);
                let y = tops[group.stage];
                tops[group.stage] += height + ROW_GAP;
                (x, y, height)
            })
            .collect();
        // A line meets a box at the middle of its first row.
        let anchor = |index: usize| match groups[index].is_matrix() {
            true => boxes[index].1 + MATRIX_TAB + MATRIX_PAD + MATRIX_LEG / 2.0,
            false => boxes[index].1 + JOB_HEIGHT / 2.0,
        };
        let edges = groups
            .iter()
            .enumerate()
            .flat_map(|(index, group)| {
                group
                    .needs
                    .iter()
                    .filter_map(|need| groups.iter().position(|other| &other.key == need))
                    .map(|from| {
                        (
                            (boxes[from].0 + BOX_WIDTH, anchor(from)),
                            (boxes[index].0, anchor(index)),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let tallest = tops.iter().copied().fold(GRAPH_PAD, f32::max);
        Self {
            boxes,
            edges,
            width: GRAPH_PAD * 2.0 + columns as f32 * BOX_WIDTH + (columns - 1) as f32 * COLUMN_GAP,
            height: tallest - ROW_GAP + GRAPH_PAD,
        }
    }
}

fn header_button(
    id: &'static str,
    glyph: &'static str,
    hint: &'static str,
    theme: &Theme,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .size(px(CONTROL_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .bg(motion::fade_color(id, wash(0.0), wash(0.10)))
        .on_hover(motion::on_hover_fade(id))
        .tooltip(tip(hint))
        .child(
            icons::icon(glyph)
                .size(px(13.0))
                .text_color(theme.text_muted),
        )
}

impl Render for RunView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let header = self.render_header(&theme, cx);
        let sidebar = self.render_sidebar(&theme, cx);
        let content: Vec<AnyElement> = match self.page {
            Page::Summary => self.render_summary(&theme, cx),
            Page::Job(id) => match self.jobs.iter().find(|job| job.id == id) {
                Some(job) => vec![self.render_job_page(job, &theme, cx)],
                None => self.render_summary(&theme, cx),
            },
            Page::WorkflowFile => vec![self.render_workflow_file(&theme)],
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(sidebar)
                    .child(
                        div()
                            .id("run-view-page")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .p(px(PAGE_PAD))
                                    .flex()
                                    .flex_col()
                                    .gap(px(CARD_GAP))
                                    .children(content),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(key: &str, needs: &[&str], stage: usize, legs: usize) -> JobGroup {
        JobGroup {
            key: key.into(),
            label: key.into(),
            needs: needs.iter().map(|need| need.to_string()).collect(),
            stage,
            jobs: (0..legs)
                .map(|leg| Job {
                    id: leg as u64,
                    name: format!("{key} {leg}"),
                    state: RunState::Success,
                    started: None,
                    completed: None,
                    steps: Vec::new(),
                    url: None,
                })
                .collect(),
        }
    }

    #[test]
    fn boxes_stand_in_columns_and_lines_join_them() {
        let groups = [
            group("prepare", &[], 0, 1),
            group("build", &["prepare"], 1, 3),
            group("publish", &["prepare", "build"], 2, 1),
        ];
        let layout = Layout::of(&groups, &[false, true, false]);
        let columns: Vec<f32> = layout.boxes.iter().map(|b| b.0).collect();
        assert!(columns[0] < columns[1] && columns[1] < columns[2]);
        // Every box starts at the top of its own column.
        assert!(layout.boxes.iter().all(|b| b.1 == GRAPH_PAD));
        assert_eq!(
            layout.boxes[1].2,
            MATRIX_TAB + MATRIX_PAD * 2.0 + 3.0 * MATRIX_LEG + MATRIX_TOGGLE
        );
        assert_eq!(layout.edges.len(), 3);
        // A line leaves the right edge of what is waited for.
        assert_eq!(layout.edges[0].0.0, columns[0] + BOX_WIDTH);
        assert_eq!(layout.edges[0].1.0, columns[1]);
        assert!(layout.width >= columns[2] + BOX_WIDTH);
    }

    #[test]
    fn a_folded_matrix_is_one_short_box() {
        let groups = [group("fmt", &[], 0, 1), group("lint", &[], 0, 3)];
        let layout = Layout::of(&groups, &[false, false]);
        assert_eq!(layout.boxes[1].1, GRAPH_PAD + JOB_HEIGHT + ROW_GAP);
        assert_eq!(layout.boxes[1].2, MATRIX_TAB + MATRIX_FOLDED);
        assert!(layout.edges.is_empty());
    }
}
