//! The GitHub Actions runs of a repository, read-only.
//!
//! Anyone who can read a repository can read its runs, so this only looks:
//! it never re-runs, cancels or dispatches anything. The requests carry the
//! same token as the author photos (the environment's, or the `gh` CLI
//! session's), which is what a private repository needs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::command::git;
use super::forge::{self, Forge, Hosted};

/// How many runs one look asks for: the recent ones, which is what the
/// panel is for. Older runs are a click away on GitHub.
const RUNS_PER_PAGE: u32 = 20;
/// The most of one answer that is read. A page of runs is well under it.
const ANSWER_LIMIT: u64 = 4 << 20;
/// A job's log. A long build's runs to a few megabytes.
const LOG_LIMIT: u64 = 32 << 20;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where a run, a job or a step stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Waiting for a runner, an approval or the job before it.
    Queued,
    Running,
    Success,
    Failure,
    Cancelled,
    /// Skipped, or finished with a neutral conclusion.
    Skipped,
}

impl RunState {
    /// From GitHub's two fields: `status` says whether it is done, and
    /// `conclusion`, once it is, how it went.
    fn of(status: &str, conclusion: Option<&str>) -> Self {
        match status {
            "in_progress" => Self::Running,
            "completed" => match conclusion {
                Some("success") => Self::Success,
                Some("cancelled") => Self::Cancelled,
                Some("skipped" | "neutral" | "stale") => Self::Skipped,
                // failure, timed_out, action_required, startup_failure.
                _ => Self::Failure,
            },
            _ => Self::Queued,
        }
    }

    /// Still going: worth looking at again soon.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    /// As a sentence says it: "succeeded 1 h ago in 15s".
    pub fn verb(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "started",
            Self::Success => "succeeded",
            Self::Failure => "failed",
            Self::Cancelled => "was cancelled",
            Self::Skipped => "was skipped",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Success => "Succeeded",
            Self::Failure => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Skipped => "Skipped",
        }
    }
}

/// One run of one workflow.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRun {
    pub id: u64,
    /// The workflow's name: `CI`, `Release`.
    pub workflow: String,
    /// What the run is about: the commit's subject or the PR's title.
    pub title: String,
    pub number: u64,
    pub branch: Option<String>,
    pub event: String,
    pub state: RunState,
    pub started: Option<DateTime<Utc>>,
    pub updated: Option<DateTime<Utc>>,
    pub url: String,
    /// The workflow file, `.github/workflows/ci.yml`, as of `head_sha`:
    /// where the jobs' dependencies are written.
    pub path: String,
    pub head_sha: String,
    /// Who started it: the pusher, or whoever pressed re-run.
    pub actor: Option<String>,
    /// 1 for the first run, then one more for each re-run.
    pub attempt: u64,
}

impl WorkflowRun {
    /// How long it ran, or has been running by `now`.
    pub fn duration(&self, now: DateTime<Utc>) -> Option<Duration> {
        span(
            self.started,
            self.state.is_active().then_some(now).or(self.updated),
        )
    }
}

/// One job of a run, with its steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub state: RunState,
    pub started: Option<DateTime<Utc>>,
    pub completed: Option<DateTime<Utc>>,
    pub steps: Vec<Step>,
    pub url: Option<String>,
}

impl Job {
    pub fn duration(&self, now: DateTime<Utc>) -> Option<Duration> {
        span(self.started, self.completed.or(Some(now)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub number: u64,
    pub name: String,
    pub state: RunState,
    pub started: Option<DateTime<Utc>>,
    pub completed: Option<DateTime<Utc>>,
}

impl Step {
    pub fn duration(&self) -> Option<Duration> {
        span(self.started, self.completed)
    }
}

/// Why there are no runs to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsError {
    /// GitHub would not show them: a private repository without a token, or
    /// a token without access to it.
    NoAccess,
    /// Too many requests without a token.
    RateLimited,
    /// No answer: offline, or GitHub down.
    Unreachable,
}

impl RunsError {
    pub fn message(self) -> &'static str {
        match self {
            Self::NoAccess => "No access. Sign in with gh auth login",
            Self::RateLimited => "GitHub rate limit reached",
            Self::Unreachable => "GitHub did not answer",
        }
    }
}

/// Whether requests go out with a token. Blocks the first time, while it
/// asks `gh`: call it on the background executor.
pub fn signed_in() -> bool {
    super::avatars::github_token().is_some()
}

/// The GitHub repository `origin` points at, if it points at one.
pub fn github_repo(repo_path: &Path) -> Option<Hosted> {
    let url = git(repo_path, &["remote", "get-url", "origin"]).ok()?;
    forge::hosted(url.trim()).filter(|hosted| hosted.forge == Forge::GitHub)
}

/// The latest runs, newest first.
pub fn workflow_runs(repo: &Hosted) -> Result<Vec<WorkflowRun>, RunsError> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/actions/runs?per_page={RUNS_PER_PAGE}",
        repo.owner, repo.repo
    );
    parse_runs(&get(&url)?)
}

/// The jobs of one run, each with its steps.
pub fn run_jobs(repo: &Hosted, run: u64) -> Result<Vec<Job>, RunsError> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/actions/runs/{run}/jobs?per_page=100",
        repo.owner, repo.repo
    );
    parse_jobs(&get(&url)?)
}

/// One run, as it stands now.
pub fn workflow_run(repo: &Hosted, run: u64) -> Result<WorkflowRun, RunsError> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/actions/runs/{run}",
        repo.owner, repo.repo
    );
    parse_run(&get(&url)?)
}

/// The workflow file as the run used it: the jobs' dependencies are
/// written there, and the run view shows it.
///
/// Read from the local checkout when it has the commit, which costs no
/// request; otherwise from GitHub.
pub fn workflow_file(repo_path: &Path, repo: &Hosted, run: &WorkflowRun) -> Option<String> {
    if run.path.is_empty() {
        return None;
    }
    let local = (!run.head_sha.is_empty())
        .then(|| {
            git(
                repo_path,
                &["show", &format!("{}:{}", run.head_sha, run.path)],
            )
            .ok()
        })
        .flatten();
    if local.is_some() {
        return local;
    }
    let url = format!(
        "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
        repo.owner,
        repo.repo,
        run.path,
        forge::escape(&run.head_sha)
    );
    String::from_utf8(get_with(&url, "application/vnd.github.raw+json", ANSWER_LIMIT).ok()?).ok()
}

/// A finished job's whole log, as GitHub keeps it: one line per output
/// line, each after a timestamp. A job still running has none yet.
pub fn job_log(repo: &Hosted, job: u64) -> Result<String, RunsError> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/actions/jobs/{job}/logs",
        repo.owner, repo.repo
    );
    let bytes = get_with(&url, "application/vnd.github+json", LOG_LIMIT)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn get(url: &str) -> Result<Vec<u8>, RunsError> {
    get_with(url, "application/vnd.github+json", ANSWER_LIMIT)
}

fn get_with(url: &str, accept: &str, limit: u64) -> Result<Vec<u8>, RunsError> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .new_agent();
    let mut request = agent
        .get(url)
        // GitHub refuses a request with no user agent outright.
        .header("User-Agent", crate::APP_NAME)
        .header("Accept", accept);
    if let Some(token) = super::avatars::github_token() {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    match request.call() {
        Ok(mut response) => response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| RunsError::Unreachable),
        Err(ureq::Error::StatusCode(code)) => Err(refusal(code)),
        Err(_) => Err(RunsError::Unreachable),
    }
}

/// What an HTTP refusal means here. GitHub answers 404, not 403, for a
/// private repository the caller cannot see; 403 and 429 are its limits.
fn refusal(code: u16) -> RunsError {
    match code {
        401 | 404 => RunsError::NoAccess,
        403 | 429 => RunsError::RateLimited,
        _ => RunsError::Unreachable,
    }
}

fn span(from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>) -> Option<Duration> {
    (to? - from?).to_std().ok()
}

#[derive(Deserialize)]
struct RunsAnswer {
    workflow_runs: Vec<RunRow>,
}

#[derive(Deserialize)]
struct RunRow {
    id: u64,
    name: Option<String>,
    display_title: Option<String>,
    run_number: u64,
    head_branch: Option<String>,
    event: String,
    status: Option<String>,
    conclusion: Option<String>,
    run_started_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    html_url: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    head_sha: String,
    actor: Option<ActorRow>,
    run_attempt: Option<u64>,
}

#[derive(Deserialize)]
struct ActorRow {
    login: String,
}

#[derive(Deserialize)]
struct JobsAnswer {
    jobs: Vec<JobRow>,
}

#[derive(Deserialize)]
struct JobRow {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    steps: Vec<StepRow>,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct StepRow {
    number: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

fn parse_runs(body: &[u8]) -> Result<Vec<WorkflowRun>, RunsError> {
    let answer: RunsAnswer = serde_json::from_slice(body).map_err(|_| RunsError::Unreachable)?;
    Ok(answer.workflow_runs.into_iter().map(run_of).collect())
}

fn parse_run(body: &[u8]) -> Result<WorkflowRun, RunsError> {
    let row: RunRow = serde_json::from_slice(body).map_err(|_| RunsError::Unreachable)?;
    Ok(run_of(row))
}

fn run_of(row: RunRow) -> WorkflowRun {
    WorkflowRun {
        id: row.id,
        workflow: row.name.unwrap_or_else(|| "Workflow".into()),
        title: row.display_title.unwrap_or_default(),
        number: row.run_number,
        branch: row.head_branch,
        event: row.event,
        state: RunState::of(
            row.status.as_deref().unwrap_or(""),
            row.conclusion.as_deref(),
        ),
        started: row.run_started_at,
        updated: row.updated_at,
        url: row.html_url,
        // A dynamic workflow's path carries `@ref`; the file is before it.
        path: row.path.split('@').next().unwrap_or_default().to_string(),
        head_sha: row.head_sha,
        actor: row.actor.map(|actor| actor.login),
        attempt: row.run_attempt.unwrap_or(1),
    }
}

fn parse_jobs(body: &[u8]) -> Result<Vec<Job>, RunsError> {
    let answer: JobsAnswer = serde_json::from_slice(body).map_err(|_| RunsError::Unreachable)?;
    Ok(answer
        .jobs
        .into_iter()
        .map(|row| Job {
            id: row.id,
            name: row.name,
            state: RunState::of(&row.status, row.conclusion.as_deref()),
            started: row.started_at,
            completed: row.completed_at,
            steps: row
                .steps
                .into_iter()
                .map(|step| Step {
                    number: step.number,
                    name: step.name,
                    state: RunState::of(&step.status, step.conclusion.as_deref()),
                    started: step.started_at,
                    completed: step.completed_at,
                })
                .collect(),
            url: row.html_url,
        })
        .collect())
}

/// What a workflow file says about its jobs: what each one is called and
/// which ones it waits for. The jobs API leaves dependencies out, and the
/// graph is drawn from them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    jobs: Vec<PlannedJob>,
}

#[derive(Debug, Clone, PartialEq)]
struct PlannedJob {
    id: String,
    name: Option<String>,
    needs: Vec<String>,
}

#[derive(Deserialize)]
struct WorkflowFile {
    #[serde(default)]
    jobs: BTreeMap<String, WorkflowJob>,
}

#[derive(Deserialize)]
struct WorkflowJob {
    name: Option<String>,
    #[serde(default)]
    needs: Needs,
}

/// `needs: build` or `needs: [prepare, build]`.
#[derive(Deserialize, Default)]
#[serde(untagged)]
enum Needs {
    #[default]
    Nothing,
    One(String),
    Many(Vec<String>),
}

impl Plan {
    pub fn parse(text: &str) -> Option<Self> {
        let file: WorkflowFile = serde_saphyr::from_str(text).ok()?;
        let jobs = file
            .jobs
            .into_iter()
            .map(|(id, job)| PlannedJob {
                id,
                name: job.name,
                needs: match job.needs {
                    Needs::Nothing => Vec::new(),
                    Needs::One(one) => vec![one],
                    Needs::Many(many) => many,
                },
            })
            .collect();
        Some(Self { jobs })
    }

    fn job(&self, id: &str) -> Option<&PlannedJob> {
        self.jobs.iter().find(|job| job.id == id)
    }

    /// The entry of the file a job of the run came from.
    fn owner_of(&self, shown: &str) -> Option<&PlannedJob> {
        // A reusable workflow's jobs are `caller / inner`.
        let shown = shown.split(" / ").next().unwrap_or(shown);
        // Plain names first: a name that is all template fixes no text and
        // would match any job.
        self.jobs.iter().find(|job| job.names(shown)).or_else(|| {
            self.jobs
                .iter()
                .filter(|job| job.patterns(shown))
                .max_by_key(|job| job.fixed_text())
        })
    }
}

impl PlannedJob {
    fn shown(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    fn templated(&self) -> bool {
        self.shown().contains("${{")
    }

    /// The job by its plain name, or a matrix leg of it: `lint (windows)`.
    fn names(&self, shown: &str) -> bool {
        let name = self.shown();
        if self.templated() {
            // Before the matrix expands, the job shows the template itself.
            return shown == name;
        }
        shown == name
            || shown
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(" ("))
    }

    /// A templated name, `build ${{ matrix.target }}`, with each expression
    /// standing for any text.
    fn patterns(&self, shown: &str) -> bool {
        self.templated() && pieces_match(&fixed_pieces(self.shown()), shown)
    }

    fn fixed_text(&self) -> usize {
        fixed_pieces(self.shown())
            .iter()
            .map(|piece| piece.len())
            .sum()
    }
}

/// The text of a template around its `${{ … }}` expressions.
fn fixed_pieces(template: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("${{") {
        pieces.push(&rest[..open]);
        rest = match rest[open..].find("}}") {
            Some(close) => &rest[open + close + 2..],
            None => "",
        };
    }
    pieces.push(rest);
    pieces
}

fn pieces_match(pieces: &[&str], text: &str) -> bool {
    let [first, middle @ .., last] = pieces else {
        return pieces.first().is_some_and(|only| *only == text);
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for piece in middle {
        let Some(at) = rest.find(piece) else {
            return false;
        };
        rest = &rest[at + piece.len()..];
    }
    rest.ends_with(last)
}

/// The jobs of one entry of the workflow file: one job, or every leg of a
/// matrix. One box in the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct JobGroup {
    pub key: String,
    pub label: String,
    /// The keys of the groups it waits for.
    pub needs: Vec<String>,
    /// Its column: one past the furthest group it waits for.
    pub stage: usize,
    pub jobs: Vec<Job>,
}

impl JobGroup {
    pub fn is_matrix(&self) -> bool {
        self.jobs.len() > 1
    }

    /// What a folded matrix says about its legs: "3 jobs completed".
    pub fn summary(&self) -> String {
        let count = |wanted: &dyn Fn(RunState) -> bool| {
            self.jobs.iter().filter(|job| wanted(job.state)).count()
        };
        let done = count(&|state| !state.is_active());
        let running = count(&|state| state == RunState::Running);
        let queued = count(&|state| state == RunState::Queued);
        let jobs = |n: usize| if n == 1 { "job" } else { "jobs" };
        let mut parts = Vec::new();
        if done > 0 {
            parts.push(format!("{done} {} completed", jobs(done)));
        }
        if running > 0 {
            parts.push(format!("{running} in progress"));
        }
        if queued > 0 {
            parts.push(format!("{queued} queued"));
        }
        parts.join(", ")
    }

    /// Where the group stands: its worst job, then its busiest.
    pub fn state(&self) -> RunState {
        let has = |state| self.jobs.iter().any(|job| job.state == state);
        [
            RunState::Failure,
            RunState::Running,
            RunState::Queued,
            RunState::Cancelled,
            RunState::Success,
        ]
        .into_iter()
        .find(|state| has(*state))
        .unwrap_or(RunState::Skipped)
    }
}

/// The run's jobs, gathered by the entry of the workflow file each came
/// from and placed in columns by what they wait for. Without a plan, every
/// job is its own group in the first column.
pub fn group_jobs(plan: Option<&Plan>, jobs: &[Job]) -> Vec<JobGroup> {
    let mut groups: Vec<JobGroup> = Vec::new();
    for job in jobs {
        let key = plan
            .and_then(|plan| plan.owner_of(&job.name))
            .map_or_else(|| format!("job:{}", job.id), |planned| planned.id.clone());
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => group.jobs.push(job.clone()),
            None => groups.push(JobGroup {
                key,
                label: String::new(),
                needs: Vec::new(),
                stage: 0,
                jobs: vec![job.clone()],
            }),
        }
    }
    let present: HashSet<String> = groups.iter().map(|group| group.key.clone()).collect();
    for group in &mut groups {
        let planned = plan.and_then(|plan| plan.job(&group.key));
        if let Some(planned) = planned {
            group.needs = planned
                .needs
                .iter()
                .filter(|need| present.contains(*need))
                .cloned()
                .collect();
        }
        group.label = match planned {
            Some(planned) if group.is_matrix() => match planned.templated() {
                true => planned.id.clone(),
                false => planned.shown().to_string(),
            },
            _ => group.jobs[0].name.clone(),
        };
    }
    let mut stages = HashMap::new();
    for index in 0..groups.len() {
        let stage = stage_of(&groups, index, &mut stages, &mut HashSet::new());
        groups[index].stage = stage;
    }
    groups
}

fn stage_of(
    groups: &[JobGroup],
    index: usize,
    known: &mut HashMap<usize, usize>,
    visiting: &mut HashSet<usize>,
) -> usize {
    if let Some(stage) = known.get(&index) {
        return *stage;
    }
    // A cycle is a broken file; GitHub would not run it, and this must not
    // recurse forever on it.
    if !visiting.insert(index) {
        return 0;
    }
    let stage = groups[index]
        .needs
        .iter()
        .filter_map(|need| groups.iter().position(|group| &group.key == need))
        .map(|need| stage_of(groups, need, known, visiting) + 1)
        .max()
        .unwrap_or(0);
    visiting.remove(&index);
    known.insert(index, stage);
    stage
}

/// A note a job left on the run: an error, a warning or a notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    pub job: String,
    pub level: AnnotationLevel,
    pub title: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AnnotationLevel {
    Failure,
    Warning,
    Notice,
}

#[derive(Deserialize)]
struct AnnotationRow {
    annotation_level: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: String,
}

/// Every job's annotations, errors first. A job is a check run on GitHub,
/// under the same id, and its annotations are asked of it one job at a
/// time. A job that does not answer leaves its notes out.
pub fn annotations(repo: &Hosted, jobs: &[Job]) -> Vec<Annotation> {
    let mut notes: Vec<Annotation> = jobs
        .iter()
        .flat_map(|job| {
            let url = format!(
                "https://api.github.com/repos/{}/{}/check-runs/{}/annotations",
                repo.owner, repo.repo, job.id
            );
            let rows: Vec<AnnotationRow> = get(&url)
                .ok()
                .and_then(|body| serde_json::from_slice(&body).ok())
                .unwrap_or_default();
            rows.into_iter().map(move |row| Annotation {
                job: job.name.clone(),
                level: match row.annotation_level.as_str() {
                    "failure" => AnnotationLevel::Failure,
                    "warning" => AnnotationLevel::Warning,
                    _ => AnnotationLevel::Notice,
                },
                title: row.title.unwrap_or_default(),
                message: row.message,
            })
        })
        .collect();
    notes.sort_by_key(|note| note.level);
    notes
}

/// How a list of annotations is counted: "2 errors and 1 notice".
pub fn annotation_count(notes: &[Annotation]) -> String {
    let count = |level| notes.iter().filter(|note| note.level == level).count();
    let named = |n: usize, one: &str, many: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    };
    let parts: Vec<String> = [
        named(count(AnnotationLevel::Failure), "error", "errors"),
        named(count(AnnotationLevel::Warning), "warning", "warnings"),
        named(count(AnnotationLevel::Notice), "notice", "notices"),
    ]
    .into_iter()
    .flatten()
    .collect();
    match parts.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One line of a job's log, as the view draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    pub kind: LineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Plain,
    /// The title of a block of output the runner folds: `▸ Runner Image`.
    Group,
    /// A command the step ran.
    Command,
    Error,
    Warning,
    Notice,
    /// Where a folded block ends. Not drawn.
    EndGroup,
}

/// A log line's second, when it carries one, and its text.
type Timed = (Option<i64>, String);

/// A job's log, cut into its steps' logs.
///
/// GitHub keeps one log per job, and marks where most steps begin: a `Run X`
/// step opens with a `##[group]Run X` block, a post step with "Post job
/// cleanup.", and Complete job with "Cleaning up orphan processes". A step
/// whose name was set in the workflow file opens with a `Run` block too, but
/// one named after its command; that one is found by time instead, at the
/// first `Run` block once it had started. Steps are in order, so each is
/// looked for after the one before.
pub fn step_logs(log: &str, steps: &[Step]) -> Vec<Vec<LogLine>> {
    let mut logs = vec![Vec::new(); steps.len()];
    if steps.is_empty() {
        return logs;
    }
    let lines: Vec<Timed> = log
        .lines()
        .map(|raw| {
            let raw = raw.trim_start_matches('\u{feff}');
            match raw.split_once(' ') {
                Some((time, text)) => match time.parse::<DateTime<Utc>>() {
                    Ok(time) => (Some(time.timestamp()), strip_escapes(text)),
                    Err(_) => (None, strip_escapes(raw)),
                },
                None => (None, strip_escapes(raw)),
            }
        })
        .collect();
    let opens_run = |text: &str| text.starts_with("##[group]Run ");
    let mut starts = vec![None; steps.len()];
    starts[0] = Some(0);
    let mut cursor = 1;
    for (index, step) in steps.iter().enumerate().skip(1) {
        let found =
            |test: &dyn Fn(&Timed) -> bool| (cursor..lines.len()).find(|&at| test(&lines[at]));
        let start = if step.name.starts_with("Run ") {
            let marker = format!("##[group]{}", step.name);
            found(&|(_, text)| *text == marker)
        } else if step.name.starts_with("Post ") {
            found(&|(_, text)| text == "Post job cleanup.")
        } else if step.name == "Complete job" {
            found(&|(_, text)| text.starts_with("Cleaning up orphan processes"))
        } else {
            None
        };
        let start = start.or_else(|| {
            let second = step.started?.timestamp();
            found(&|(time, text)| opens_run(text) && time.is_some_and(|time| time >= second))
        });
        if let Some(start) = start {
            starts[index] = Some(start);
            cursor = start + 1;
        }
    }
    let mut current = 0;
    for (at, (_, text)) in lines.into_iter().enumerate() {
        if let Some(next) = (current + 1..steps.len()).find(|&step| starts[step] == Some(at)) {
            current = next;
        }
        if let Some(line) = log_line(&text) {
            logs[current].push(line);
        }
    }
    logs
}

/// Text without the terminal's colour codes, which the runner keeps.
fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\u{1b}' {
            out.push(character);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            // Parameters, then one final letter.
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        }
    }
    out
}

/// A line's text without the runner's markers, and what kind it is.
fn log_line(text: &str) -> Option<LogLine> {
    let marked = |marker: &str| text.strip_prefix(marker).map(str::to_string);
    let (text, kind) = if text.starts_with("##[endgroup]") {
        (String::new(), LineKind::EndGroup)
    } else if let Some(rest) = marked("##[group]") {
        (rest, LineKind::Group)
    } else if let Some(rest) = marked("##[error]") {
        (rest, LineKind::Error)
    } else if let Some(rest) = marked("##[warning]") {
        (rest, LineKind::Warning)
    } else if let Some(rest) = marked("##[notice]") {
        (rest, LineKind::Notice)
    } else if let Some(rest) = marked("[command]") {
        (rest, LineKind::Command)
    } else if text.starts_with("##[") {
        // The runner's own bookkeeping (`##[start-action …]`), which GitHub
        // does not show either.
        return None;
    } else {
        (text.to_string(), LineKind::Plain)
    };
    Some(LogLine { text, kind })
}

/// A duration the way a run list says it: `45s`, `3m 12s`, `1h 4m`.
pub fn short_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_reads_its_state_from_status_and_conclusion() {
        assert_eq!(RunState::of("queued", None), RunState::Queued);
        assert_eq!(RunState::of("waiting", None), RunState::Queued);
        assert_eq!(RunState::of("in_progress", None), RunState::Running);
        assert_eq!(
            RunState::of("completed", Some("success")),
            RunState::Success
        );
        assert_eq!(
            RunState::of("completed", Some("timed_out")),
            RunState::Failure
        );
        assert_eq!(
            RunState::of("completed", Some("cancelled")),
            RunState::Cancelled
        );
        assert_eq!(
            RunState::of("completed", Some("skipped")),
            RunState::Skipped
        );
        assert!(RunState::Queued.is_active() && RunState::Running.is_active());
        assert!(!RunState::Failure.is_active());
    }

    #[test]
    fn a_page_of_runs_parses_into_runs() {
        let body = br#"{"total_count":2,"workflow_runs":[
            {"id":7,"name":"CI","display_title":"tabs: drag","run_number":41,
             "head_branch":"main","event":"push","status":"completed","conclusion":"failure",
             "run_started_at":"2026-11-26T10:00:00Z","updated_at":"2026-11-26T10:03:12Z",
             "html_url":"https://github.com/o/r/actions/runs/7"},
            {"id":8,"name":null,"display_title":null,"run_number":42,
             "head_branch":null,"event":"workflow_dispatch","status":"in_progress","conclusion":null,
             "run_started_at":"2026-11-26T11:00:00Z","updated_at":"2026-11-26T11:00:05Z",
             "html_url":"https://github.com/o/r/actions/runs/8"}]}"#;
        let runs = parse_runs(body).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].workflow, "CI");
        assert_eq!(runs[0].state, RunState::Failure);
        assert_eq!(runs[0].branch.as_deref(), Some("main"));
        let now = Utc::now();
        assert_eq!(runs[0].duration(now), Some(Duration::from_secs(192)));
        assert_eq!(runs[1].workflow, "Workflow");
        assert_eq!(runs[1].state, RunState::Running);
        // A run still going is timed against now, not its last update.
        let later = "2026-11-26T11:01:00Z".parse().unwrap();
        assert_eq!(runs[1].duration(later), Some(Duration::from_secs(60)));
    }

    #[test]
    fn jobs_parse_with_their_steps() {
        let body = br#"{"total_count":1,"jobs":[{"id":3,"name":"test (windows)",
            "status":"completed","conclusion":"success",
            "started_at":"2026-11-26T10:00:00Z","completed_at":"2026-11-26T10:00:45Z",
            "steps":[{"number":1,"name":"Set up job","status":"completed","conclusion":"success"},
                     {"number":2,"name":"Run tests","status":"completed","conclusion":"skipped"}]}]}"#;
        let jobs = parse_jobs(body).unwrap();
        assert_eq!(jobs[0].name, "test (windows)");
        assert_eq!(jobs[0].duration(Utc::now()), Some(Duration::from_secs(45)));
        assert_eq!(jobs[0].steps.len(), 2);
        assert_eq!(jobs[0].steps[1].state, RunState::Skipped);
    }

    #[test]
    fn refusals_say_why() {
        assert_eq!(refusal(404), RunsError::NoAccess);
        assert_eq!(refusal(401), RunsError::NoAccess);
        assert_eq!(refusal(403), RunsError::RateLimited);
        assert_eq!(refusal(500), RunsError::Unreachable);
    }

    #[test]
    fn durations_read_short() {
        assert_eq!(short_duration(Duration::from_secs(45)), "45s");
        assert_eq!(short_duration(Duration::from_secs(192)), "3m 12s");
        assert_eq!(short_duration(Duration::from_secs(3840)), "1h 4m");
    }
    fn job(id: u64, name: &str, state: RunState) -> Job {
        Job {
            id,
            name: name.into(),
            state,
            started: None,
            completed: None,
            steps: Vec::new(),
            url: None,
        }
    }

    const RELEASE: &str = r#"
name: Release
on:
  push:
    tags: ["v*"]
jobs:
  prepare:
    runs-on: ubuntu-latest
    steps: [{run: echo}]
  build:
    name: ${{ matrix.target }}
    needs: prepare
    strategy:
      matrix:
        include:
          - target: x86_64-unknown-linux-gnu
    steps: [{run: echo}]
  publish:
    needs: [prepare, build]
    steps: [{run: echo}]
"#;

    #[test]
    fn a_workflow_file_reads_into_jobs_and_what_they_wait_for() {
        let plan = Plan::parse(RELEASE).unwrap();
        assert_eq!(plan.job("build").unwrap().needs, ["prepare"]);
        assert_eq!(plan.job("publish").unwrap().needs, ["prepare", "build"]);
        assert!(plan.job("prepare").unwrap().needs.is_empty());
    }

    #[test]
    fn jobs_fall_into_columns_by_what_they_wait_for() {
        let plan = Plan::parse(RELEASE).unwrap();
        let jobs = [
            job(1, "prepare", RunState::Success),
            job(2, "x86_64-unknown-linux-gnu", RunState::Success),
            job(3, "aarch64-apple-darwin", RunState::Failure),
            job(4, "publish", RunState::Queued),
        ];
        let groups = group_jobs(Some(&plan), &jobs);
        let keys: Vec<_> = groups.iter().map(|group| group.key.as_str()).collect();
        assert_eq!(keys, ["prepare", "build", "publish"]);
        let stages: Vec<_> = groups.iter().map(|group| group.stage).collect();
        assert_eq!(stages, [0, 1, 2]);
        let build = &groups[1];
        assert!(build.is_matrix());
        assert_eq!(build.label, "build");
        assert_eq!(build.state(), RunState::Failure);
        assert_eq!(groups[2].needs, ["prepare", "build"]);
    }

    #[test]
    fn matrix_legs_find_their_job_by_name() {
        let plan = Plan::parse(
            "jobs:\n  fmt:\n    steps: []\n  lint:\n    name: lint (${{ matrix.os }})\n    steps: []\n  test:\n    steps: []\n",
        )
        .unwrap();
        let jobs = [
            job(1, "fmt", RunState::Success),
            job(2, "lint (ubuntu-latest)", RunState::Success),
            job(3, "lint (windows-latest)", RunState::Running),
            job(4, "test (macos)", RunState::Success),
        ];
        let groups = group_jobs(Some(&plan), &jobs);
        let keys: Vec<_> = groups.iter().map(|group| group.key.as_str()).collect();
        assert_eq!(keys, ["fmt", "lint", "test"]);
        assert_eq!(groups[1].jobs.len(), 2);
        assert_eq!(groups[1].state(), RunState::Running);
        // A matrix without a name of its own is its legs' `id (…)`.
        assert_eq!(groups[2].label, "test (macos)");
        assert!(groups.iter().all(|group| group.stage == 0));
    }

    #[test]
    fn without_a_plan_every_job_stands_alone() {
        let jobs = [
            job(1, "a", RunState::Success),
            job(2, "b", RunState::Success),
        ];
        let groups = group_jobs(None, &jobs);
        assert_eq!(groups.len(), 2);
        assert!(
            groups
                .iter()
                .all(|group| group.stage == 0 && !group.is_matrix())
        );
    }

    #[test]
    fn templates_match_around_their_expressions() {
        assert!(pieces_match(
            &fixed_pieces("build ${{ matrix.t }}"),
            "build arm"
        ));
        assert!(pieces_match(
            &fixed_pieces("${{ a }} on ${{ b }}"),
            "x on y"
        ));
        assert!(!pieces_match(
            &fixed_pieces("build ${{ matrix.t }}"),
            "test arm"
        ));
        assert!(pieces_match(&fixed_pieces("plain"), "plain"));
    }

    #[test]
    fn a_dependency_cycle_does_not_hang() {
        let plan = Plan::parse("jobs:\n  a:\n    needs: b\n  b:\n    needs: a\n").unwrap();
        let jobs = [job(1, "a", RunState::Queued), job(2, "b", RunState::Queued)];
        assert_eq!(group_jobs(Some(&plan), &jobs).len(), 2);
    }

    #[test]
    fn this_repositorys_own_workflows_parse() {
        let release = Plan::parse(include_str!("../../.github/workflows/release.yml")).unwrap();
        assert_eq!(release.job("publish").unwrap().needs, ["prepare", "build"]);
        let ci = Plan::parse(include_str!("../../.github/workflows/ci.yml")).unwrap();
        assert!(ci.job("lint").unwrap().templated());
    }
    fn step(number: u64, name: &str, started: &str) -> Step {
        Step {
            number,
            name: name.into(),
            state: RunState::Success,
            started: Some(started.parse().unwrap()),
            completed: None,
        }
    }

    #[test]
    fn a_job_log_falls_into_its_steps_at_their_markers() {
        let steps = [
            step(1, "Set up job", "2026-11-26T10:00:00Z"),
            step(2, "Run actions/checkout@v4", "2026-11-26T10:00:01Z"),
            step(3, "Install", "2026-11-26T10:00:02Z"),
            step(4, "Post Run actions/checkout@v4", "2026-11-26T10:00:03Z"),
            step(5, "Complete job", "2026-11-26T10:00:03Z"),
        ];
        let log = "\u{feff}2026-11-26T10:00:00.1000000Z Current runner version: '2.338.2'\n\
                   2026-11-26T10:00:00.2000000Z ##[group]Runner Image\n\
                   2026-11-26T10:00:00.3000000Z Image: ubuntu-24.04\n\
                   2026-11-26T10:00:00.4000000Z ##[endgroup]\n\
                   2026-11-26T10:00:01.0000000Z Complete job name: fmt\n\
                   2026-11-26T10:00:01.1000000Z ##[group]Run actions/checkout@v4\n\
                   2026-11-26T10:00:02.2000000Z \u{1b}[36;1mFetching\u{1b}[0m the repository\n\
                   2026-11-26T10:00:02.5000000Z ##[group]Run cargo install --locked\n\
                   2026-11-26T10:00:02.6000000Z ##[error]Process completed with exit code 101.\n\
                   2026-11-26T10:00:02.7000000Z ##[end-action id=x;outcome=failure]\n\
                   2026-11-26T10:00:03.0000000Z Post job cleanup.\n\
                   2026-11-26T10:00:03.1000000Z Cleaning up orphan processes\n";
        let logs = step_logs(log, &steps);
        let texts = |step: usize| -> Vec<&str> {
            logs[step].iter().map(|line| line.text.as_str()).collect()
        };
        // The line after setup, though in the next step's second, is setup's.
        assert_eq!(texts(0).last(), Some(&"Complete job name: fmt"));
        assert_eq!(logs[0][1].kind, LineKind::Group);
        assert_eq!(
            texts(1),
            ["Run actions/checkout@v4", "Fetching the repository"]
        );
        // A step named in the file is found by time, at its Run block.
        assert_eq!(texts(2)[0], "Run cargo install --locked");
        assert_eq!(logs[2][1].kind, LineKind::Error);
        assert_eq!(logs[2].len(), 2, "bookkeeping lines are left out");
        assert_eq!(texts(3), ["Post job cleanup."]);
        assert_eq!(texts(4), ["Cleaning up orphan processes"]);
    }

    #[test]
    fn a_folded_matrix_counts_its_legs() {
        let group = JobGroup {
            key: "lint".into(),
            label: "lint".into(),
            needs: Vec::new(),
            stage: 0,
            jobs: vec![
                job(1, "a", RunState::Success),
                job(2, "b", RunState::Failure),
                job(3, "c", RunState::Running),
            ],
        };
        assert_eq!(group.summary(), "2 jobs completed, 1 in progress");
    }

    #[test]
    fn annotations_are_counted_in_words() {
        let note = |level| Annotation {
            job: "lint".into(),
            level,
            title: String::new(),
            message: String::new(),
        };
        let notes = [
            note(AnnotationLevel::Failure),
            note(AnnotationLevel::Failure),
            note(AnnotationLevel::Notice),
        ];
        assert_eq!(annotation_count(&notes), "2 errors and 1 notice");
        assert_eq!(annotation_count(&notes[2..]), "1 notice");
        assert_eq!(annotation_count(&[]), "");
    }
}
