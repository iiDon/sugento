//! Sugento: a desktop app that runs a team of coding agents.
//!
//! You talk to one orchestrator per project. It hands work to a team lead per
//! repo, and each lead starts workers that do one task each in their own git
//! worktree. This file holds the app's state and what happens on each event.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod demo;
mod github;
mod icons;
mod map;
mod model;
mod prompts;
mod runner;
mod store;
mod style;
mod ui;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::{Element, Subscription, Task, Theme};

use actions::Action;
use model::{Agent, AgentId, Card, Column, ModelSpec, PrInfo, Project, Repo, Role, State, Who};
use runner::{RunEvent, TurnRequest};

/// How long the dot on a map line travels.
const PULSE: Duration = Duration::from_millis(1400);
/// The screen is redrawn this often, which is what makes the map move.
const TICK: Duration = Duration::from_millis(33);
/// How long the "a worker is born" effect on the map lasts.
const BIRTH: Duration = Duration::from_millis(1700);
/// Seconds into that effect at which the new card lands on the board.
const LAND: f32 = 1.3;
/// How long a card stays lit after it appears or changes column.
const GLOW: Duration = Duration::from_millis(3200);
/// How long the card popup takes to slide in.
const POPUP: Duration = Duration::from_millis(220);
/// GitHub is asked for pull request news every 30 seconds.
const POLL_EVERY_TICKS: u64 = 900;
/// The window icon: 64 by 64 pixels, four bytes each.
const ICON: &[u8] = include_bytes!("../assets/logo/icon-64.rgba");

fn main() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("Sugento")
        .theme(App::theme)
        .subscription(App::subscription)
        .window(iced::window::Settings {
            size: iced::Size::new(1480.0, 880.0),
            min_size: Some(iced::Size::new(1100.0, 640.0)),
            icon: iced::window::icon::from_rgba(ICON.to_vec(), 64, 64).ok(),
            ..iced::window::Settings::default()
        })
        .antialiasing(true)
        .scale_factor(App::scale)
        .run()
}

/// A dot travelling between the orchestrator and one lead.
pub struct Pulse {
    project: usize,
    lead: AgentId,
    /// True when the message goes from the orchestrator down to the lead.
    down: bool,
    at: Instant,
}

/// A worker being started: a spark runs from the orchestrator through the
/// lead and drops onto the board, where the new card appears.
pub struct Birth {
    project: usize,
    lead: AgentId,
    card: u64,
    at: Instant,
}

/// The new-project form.
pub struct Form {
    pub name: String,
    pub repos: Vec<String>,
    pub chief: String,
    pub workers: String,
    pub full_access: bool,
    /// Whether the model and access settings are shown.
    pub advanced: bool,
    pub error: Option<String>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            name: String::new(),
            repos: vec![String::new()],
            chief: "claude:fable".to_owned(),
            workers: "claude:haiku, claude:sonnet".to_owned(),
            full_access: false,
            advanced: false,
            error: None,
        }
    }
}

/// The text fields of the settings page, until the user saves them.
pub struct Settings {
    pub name: String,
    pub chief: String,
    pub workers: String,
    pub error: Option<String>,
    pub saved: bool,
    /// The delete button was pressed once; the next press deletes.
    pub confirm_delete: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    /// Show one repo's board big (`Some`) or all boards (`None`).
    Focus(Option<usize>),
    OpenCard(u64),
    ClosePopup,
    /// Open the chat with an agent and close any popup.
    ChatWith(AgentId),
    OpenSettings,
    CloseSettings,
    SetName(String),
    SetChief(String),
    SetWorkers(String),
    SaveSettings,
    ToggleAccess,
    Parallel(i32),
    FixTries(i32),
    Zoom(i32),
    AddRepo,
    RepoAdded(Option<PathBuf>),
    DeleteProject,
    SelectProject(usize),
    NewProject,
    FormName(String),
    FormRepo(usize, String),
    FormAddRepo,
    FormRemoveRepo(usize),
    FormBrowse(usize),
    FormBrowsed(usize, Option<PathBuf>),
    FormChief(String),
    FormWorkers(String),
    FormToggleAccess,
    FormToggleAdvanced,
    FormCreate,
    FormCancel,
    SelectAgent(AgentId),
    Input(String),
    Send,
    Stop(AgentId),
    /// Something happened in an agent's running turn.
    Run(usize, AgentId, RunEvent),
    /// A worker's worktree was created (or not).
    Worktree(usize, u64, Result<(), String>),
    PollGithub,
    Prs(usize, usize, Result<Vec<PrInfo>, String>),
    Merge(u64),
    Merged(usize, Result<(), String>),
    DismissCard(u64),
}

pub struct App {
    pub state: State,
    pub form: Option<Form>,
    pub selected: Option<AgentId>,
    pub input: String,
    pub phase: f32,
    pub notice: Option<String>,
    pub focus: Option<usize>,
    pub settings: Option<Settings>,
    popup: Option<(u64, Instant)>,
    ticks: u64,
    pulses: Vec<Pulse>,
    births: Vec<Birth>,
    /// The column every card was in at the last look, to notice moves.
    seen: HashMap<(usize, u64), Column>,
    watched: bool,
    /// When a card last appeared or changed column.
    moved: HashMap<(usize, u64), Instant>,
    started: Instant,
    demo_step: u64,
    demo_cards: std::collections::VecDeque<u64>,
    /// Lets the Stop button end a running turn.
    handles: HashMap<(usize, AgentId), iced::task::Handle>,
    /// `--demo`: sample data, nothing runs and nothing is saved.
    demo: bool,
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let demo = std::env::args().any(|arg| arg == "--demo");
        let mut state = if demo { demo::state() } else { store::load() };
        if state
            .current
            .is_some_and(|index| index >= state.projects.len())
        {
            state.current = None;
        }
        if !demo {
            for project in &mut state.projects {
                project.refresh_cards();
            }
        }
        let mut app = Self {
            state,
            form: None,
            selected: None,
            input: String::new(),
            phase: 0.0,
            notice: None,
            focus: None,
            settings: None,
            popup: None,
            ticks: 0,
            pulses: Vec::new(),
            births: Vec::new(),
            seen: HashMap::new(),
            watched: false,
            moved: HashMap::new(),
            started: Instant::now(),
            demo_step: 0,
            demo_cards: std::collections::VecDeque::new(),
            handles: HashMap::new(),
            demo,
        };
        app.selected = app.project().and_then(Project::chief).map(|a| a.id);
        // For screenshots of the demo: `--popup` opens a card, `--solo` one board.
        if demo && std::env::args().any(|arg| arg == "--popup") {
            let card = app.project().and_then(|p| p.cards.get(4)).map(|c| c.id);
            app.popup = card.map(|id| (id, Instant::now()));
        }
        if demo && std::env::args().any(|arg| arg == "--solo") {
            app.focus = Some(0);
        }
        if demo && std::env::args().any(|arg| arg == "--settings") {
            let _ = app.update(Message::OpenSettings);
        }
        // Start-up options for scripts:
        //   --new-project <repo folder>   make a project from one repo
        //   --say "<text>"                send a first message to the orchestrator
        let option = |name: &str| {
            let mut args = std::env::args().skip_while(move |arg| arg != name);
            args.nth(1)
        };
        let mut start = Task::none();
        if !demo {
            if let Some(repo) = option("--new-project") {
                let mut form = Form::default();
                form.name = PathBuf::from(&repo)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                form.repos = vec![repo];
                app.form = Some(form);
                app.create_project();
            }
            if let Some(text) = option("--say") {
                app.input = text;
                start = app.send();
            }
        }
        (app, start)
    }

    /// Zoom of the whole window. Set `SUGENTO_SCALE=0.8` to fit more on screen.
    fn scale(&self) -> f32 {
        std::env::var("SUGENTO_SCALE")
            .ok()
            .and_then(|raw| raw.parse::<f32>().ok())
            .unwrap_or(self.state.scale)
            .clamp(0.6, 1.6)
    }

    fn theme(&self) -> Theme {
        style::theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        iced::time::every(TICK).map(|_| Message::Tick)
    }

    fn view(&self) -> Element<'_, Message> {
        ui::view(self)
    }

    fn save(&self) {
        if !self.demo {
            store::save(&self.state);
        }
    }

    pub fn project(&self) -> Option<&Project> {
        self.state.projects.get(self.state.current?)
    }

    /// The travelling dot on a lead's line, if a message is on its way:
    /// its position from the orchestrator (0) to the lead (1), and whether
    /// it goes down.
    pub fn pulse(&self, lead: AgentId) -> Option<(f32, bool)> {
        let current = self.state.current?;
        let pulse = self
            .pulses
            .iter()
            .rev()
            .find(|p| p.project == current && p.lead == lead)?;
        let t = (pulse.at.elapsed().as_secs_f32() / PULSE.as_secs_f32()).min(1.0);
        Some((if pulse.down { t } else { 1.0 - t }, pulse.down))
    }

    /// The open card popup and how far its slide-in has come (0 to 1).
    pub fn popup(&self) -> Option<(u64, f32)> {
        let (card, opened) = self.popup?;
        let t = (opened.elapsed().as_secs_f32() / POPUP.as_secs_f32()).min(1.0);
        // Ease out: fast at first, then it settles.
        Some((card, 1.0 - (1.0 - t).powi(3)))
    }

    /// Seconds since the app started; drives smooth, never-ending motion.
    pub fn clock(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// How lit a card is: 1 right after it appeared or changed column, then
    /// down to 0.
    pub fn glow(&self, card: u64) -> f32 {
        let Some(current) = self.state.current else {
            return 0.0;
        };
        self.moved
            .get(&(current, card))
            .map(|at| (1.0 - at.elapsed().as_secs_f32() / GLOW.as_secs_f32()).max(0.0))
            .unwrap_or(0.0)
    }

    /// How far a new card has come onto the board (0 to 1). A card stays
    /// hidden until its spark has landed.
    pub fn reveal(&self, card: u64) -> f32 {
        let current = self.state.current;
        self.births
            .iter()
            .find(|b| Some(b.project) == current && b.card == card)
            .map(|b| ((b.at.elapsed().as_secs_f32() - LAND) / 0.35).clamp(0.0, 1.0))
            .unwrap_or(1.0)
    }

    /// The running "worker is born" effects of one lead, each from 0 to 1.
    pub fn births(&self, lead: AgentId) -> Vec<f32> {
        let current = self.state.current;
        self.births
            .iter()
            .filter(|b| Some(b.project) == current && b.lead == lead)
            .map(|b| (b.at.elapsed().as_secs_f32() / BIRTH.as_secs_f32()).min(1.0))
            .collect()
    }

    /// Notices cards that are new or changed column, so they can light up.
    fn watch_cards(&mut self) {
        for (pi, project) in self.state.projects.iter().enumerate() {
            for card in &project.cards {
                let before = self.seen.insert((pi, card.id), card.column);
                if self.watched && before != Some(card.column) {
                    self.moved.insert((pi, card.id), Instant::now());
                }
            }
        }
        self.watched = true;
        self.moved.retain(|_, at| at.elapsed() < GLOW);
    }

    /// Keeps the demo alive: messages travel, labels change, and now and
    /// then a new worker is born.
    fn demo_tick(&mut self) {
        const DOING: [&str; 6] = [
            "Editing checkout.tsx",
            "Running npm test",
            "Reading the API client",
            "Writing a migration",
            "Fixing a type error",
            "Pushing the branch",
        ];
        const TITLES: [&str; 5] = [
            "Email the gift card receipt",
            "Gift card balance endpoint",
            "Apply gift card at checkout",
            "Show expiry date on the card",
            "Refund to a gift card",
        ];
        let Some(project) = self.state.projects.get_mut(0) else {
            return;
        };
        if self.ticks.is_multiple_of(75) {
            let turn = (self.ticks / 75) as usize;
            let working = project
                .cards
                .iter_mut()
                .filter(|c| c.column == Column::Working);
            for (index, card) in working.enumerate() {
                card.label = DOING[(turn + index * 2) % DOING.len()].to_owned();
            }
        }
        if self.ticks % 150 != 60 {
            return;
        }
        self.demo_step += 1;
        let step = self.demo_step as usize;
        let repo = (step / 3) % project.repos.len().max(1);
        let Some(lead) = project.lead_of(repo).map(|a| (a.id, a.name.clone())) else {
            return;
        };
        if step % 3 != 1 {
            self.pulses.push(Pulse {
                project: 0,
                lead: lead.0,
                down: step % 3 == 0,
                at: Instant::now(),
            });
            return;
        }
        if self.demo_cards.len() >= 2
            && let Some(old) = self.demo_cards.pop_front()
        {
            let worker = project.cards.iter().find(|c| c.id == old).map(|c| c.worker);
            project.cards.retain(|c| c.id != old);
            project.agents.retain(|a| Some(a.id) != worker);
        }
        let title = TITLES[(step / 3) % TITLES.len()];
        let card_id = project.next();
        let worker_id = project.next();
        let spec = project
            .worker_specs
            .first()
            .cloned()
            .unwrap_or_else(|| project.chief_spec.clone());
        let mut worker = Agent::new(
            worker_id,
            format!("worker:{card_id}"),
            Role::Worker {
                repo,
                card: card_id,
            },
            spec,
            PathBuf::new(),
        );
        worker.busy = true;
        worker.push(Who::From(lead.1), title);
        project.agents.push(worker);
        project.cards.push(Card {
            id: card_id,
            repo,
            title: title.to_owned(),
            branch: model::slug(title),
            worktree: PathBuf::new(),
            worker: worker_id,
            issue: Some(card_id + 200),
            pr: None,
            column: Column::Working,
            label: "Setting up".to_owned(),
            updated: model::now(),
            needs_user: false,
            needs_label: String::new(),
            done: false,
            last_alert: String::new(),
            fix_attempts: 0,
        });
        self.demo_cards.push_back(card_id);
        self.births.push(Birth {
            project: 0,
            lead: lead.0,
            card: card_id,
            at: Instant::now(),
        });
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        // The demo only shows the screen: picking things works, nothing else.
        if self.demo
            && !matches!(
                message,
                Message::Tick
                    | Message::SelectAgent(_)
                    | Message::Input(_)
                    | Message::Focus(_)
                    | Message::OpenCard(_)
                    | Message::ClosePopup
                    | Message::ChatWith(_)
                    | Message::OpenSettings
                    | Message::CloseSettings
            )
        {
            return Task::none();
        }
        match message {
            Message::Tick => {
                self.phase = (self.phase + 0.01) % 1.0;
                self.ticks += 1;
                self.pulses.retain(|pulse| pulse.at.elapsed() < PULSE);
                self.births.retain(|birth| birth.at.elapsed() < BIRTH);
                if self.demo {
                    self.demo_tick();
                }
                self.watch_cards();
                if self.ticks.is_multiple_of(POLL_EVERY_TICKS) && !self.demo {
                    return self.poll_all();
                }
                Task::none()
            }
            Message::Focus(repo) => {
                self.focus = repo;
                Task::none()
            }
            Message::OpenCard(card) => {
                self.popup = Some((card, Instant::now()));
                Task::none()
            }
            Message::ClosePopup => {
                self.popup = None;
                Task::none()
            }
            Message::ChatWith(id) => {
                self.popup = None;
                self.selected = Some(id);
                Task::none()
            }
            Message::OpenSettings => {
                self.form = None;
                self.settings = self.project().map(|project| Settings {
                    name: project.name.clone(),
                    chief: project.chief_spec.label(),
                    workers: project
                        .worker_specs
                        .iter()
                        .map(ModelSpec::label)
                        .collect::<Vec<_>>()
                        .join(", "),
                    error: None,
                    saved: false,
                    confirm_delete: false,
                });
                Task::none()
            }
            Message::CloseSettings => {
                self.settings = None;
                Task::none()
            }
            Message::SetName(value) => self.edit_settings(|s| s.name = value),
            Message::SetChief(value) => self.edit_settings(|s| s.chief = value),
            Message::SetWorkers(value) => self.edit_settings(|s| s.workers = value),
            Message::SaveSettings => {
                self.save_settings();
                Task::none()
            }
            Message::ToggleAccess => self.edit_project(|p| p.full_access = !p.full_access),
            Message::Parallel(step) => self.edit_project(|p| {
                p.max_running = (p.max_running as i32 + step).clamp(1, 12) as usize;
            }),
            Message::FixTries(step) => self.edit_project(|p| {
                p.max_fix = (p.max_fix as i32 + step).clamp(0, 10) as u32;
            }),
            Message::Zoom(step) => {
                let percent = (self.state.scale * 100.0).round() as i32 + step * 10;
                self.state.scale = percent.clamp(70, 150) as f32 / 100.0;
                self.save();
                Task::none()
            }
            Message::AddRepo => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Pick a repo folder")
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_path_buf())
                },
                Message::RepoAdded,
            ),
            Message::RepoAdded(path) => {
                if let Some(path) = path {
                    self.add_repo(path);
                }
                Task::none()
            }
            Message::DeleteProject => {
                self.delete_project();
                Task::none()
            }
            Message::SelectProject(index) => {
                if index < self.state.projects.len() {
                    self.state.current = Some(index);
                    self.form = None;
                    self.settings = None;
                    self.focus = None;
                    self.popup = None;
                    self.selected = self.project().and_then(Project::chief).map(|a| a.id);
                    self.save();
                }
                Task::none()
            }
            Message::NewProject => {
                self.settings = None;
                self.form = Some(Form::default());
                Task::none()
            }
            Message::FormName(value) => self.edit_form(|form| form.name = value),
            Message::FormRepo(index, value) => self.edit_form(|form| {
                if let Some(slot) = form.repos.get_mut(index) {
                    *slot = value;
                }
            }),
            Message::FormAddRepo => self.edit_form(|form| form.repos.push(String::new())),
            Message::FormRemoveRepo(index) => self.edit_form(|form| {
                if form.repos.len() > 1 && index < form.repos.len() {
                    form.repos.remove(index);
                }
            }),
            Message::FormBrowse(index) => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Pick a repo folder")
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_path_buf())
                },
                move |path| Message::FormBrowsed(index, path),
            ),
            Message::FormBrowsed(index, path) => self.edit_form(|form| {
                if let (Some(path), Some(slot)) = (path, form.repos.get_mut(index)) {
                    *slot = path.display().to_string();
                    // Save the user a step: name the project after its first folder.
                    if form.name.trim().is_empty() {
                        if let Some(folder) = path.file_name() {
                            form.name = folder.to_string_lossy().into_owned();
                        }
                    }
                }
            }),
            Message::FormChief(value) => self.edit_form(|form| form.chief = value),
            Message::FormWorkers(value) => self.edit_form(|form| form.workers = value),
            Message::FormToggleAccess => {
                self.edit_form(|form| form.full_access = !form.full_access)
            }
            Message::FormToggleAdvanced => self.edit_form(|form| form.advanced = !form.advanced),
            Message::FormCancel => {
                self.form = None;
                Task::none()
            }
            Message::FormCreate => {
                self.create_project();
                Task::none()
            }
            Message::SelectAgent(id) => {
                self.selected = Some(id);
                Task::none()
            }
            Message::Input(value) => {
                self.input = value;
                Task::none()
            }
            Message::Send => self.send(),
            Message::Stop(id) => {
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                if let Some(handle) = self.handles.remove(&(pi, id)) {
                    handle.abort();
                }
                if let Some(agent) = self.state.projects[pi].agent_mut(id) {
                    agent.busy = false;
                    agent.activity.clear();
                    agent.turn_text.clear();
                    agent.push(Who::System, "Stopped by you.");
                }
                self.after_change(pi)
            }
            Message::Run(pi, id, event) => self.on_run(pi, id, event),
            Message::Worktree(pi, card_id, result) => self.on_worktree(pi, card_id, result),
            Message::PollGithub => self.poll_all(),
            Message::Prs(pi, repo, Ok(prs)) => self.on_prs(pi, repo, &prs),
            Message::Prs(_, _, Err(error)) => {
                self.notice = Some(format!("GitHub: {error}"));
                Task::none()
            }
            Message::Merge(card_id) => self.merge(card_id),
            Message::Merged(pi, result) => {
                match result {
                    Ok(()) => self.notice = None,
                    Err(error) => self.notice = Some(format!("Merge failed: {error}")),
                }
                self.poll_project(pi)
            }
            Message::DismissCard(card_id) => {
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                self.popup = None;
                self.remove_card(pi, card_id);
                self.after_change(pi)
            }
        }
    }

    fn edit_settings(&mut self, change: impl FnOnce(&mut Settings)) -> Task<Message> {
        if let Some(settings) = &mut self.settings {
            change(settings);
            settings.saved = false;
            settings.confirm_delete = false;
        }
        Task::none()
    }

    /// Changes a setting of the current project and saves at once.
    fn edit_project(&mut self, change: impl FnOnce(&mut Project)) -> Task<Message> {
        if let Some(project) = self
            .state
            .current
            .and_then(|pi| self.state.projects.get_mut(pi))
        {
            change(project);
        }
        self.save();
        Task::none()
    }

    /// Applies the name and model fields of the settings page.
    fn save_settings(&mut self) {
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let name = settings.name.trim();
        let chief = ModelSpec::parse(&settings.chief);
        let workers: Vec<ModelSpec> = settings
            .workers
            .split(',')
            .filter_map(ModelSpec::parse)
            .collect();
        let (Some(chief), false, false) = (chief, name.is_empty(), workers.is_empty()) else {
            settings.error = Some(
                "Need a name, an orchestrator model like claude:fable, and at least one worker model."
                    .to_owned(),
            );
            return;
        };
        project.name = name.to_owned();
        project.worker_specs = workers;
        for agent in project
            .agents
            .iter_mut()
            .filter(|a| !matches!(a.role, Role::Worker { .. }))
        {
            // A chat cannot move between tools, so a new tool starts fresh.
            if agent.spec.provider != chief.provider {
                agent.session = None;
                agent.primed = false;
            }
            agent.spec = chief.clone();
        }
        project.chief_spec = chief;
        settings.error = None;
        settings.saved = true;
        self.save();
    }

    /// Adds a repo, with its own team lead, to the current project.
    fn add_repo(&mut self, path: PathBuf) {
        let Some(project) = self
            .state
            .current
            .and_then(|pi| self.state.projects.get_mut(pi))
        else {
            return;
        };
        let problem = if !path.join(".git").exists() {
            Some("That folder is not a git repo (no .git inside).")
        } else if project.repos.iter().any(|r| r.path == path) {
            Some("That repo is already in the project.")
        } else {
            None
        };
        if let Some(problem) = problem {
            if let Some(settings) = &mut self.settings {
                settings.error = Some(problem.to_owned());
            }
            return;
        }
        let folder = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".to_owned());
        let mut name = model::slug(&folder).replace('/', "-");
        if project.repos.iter().any(|r| r.name == name) {
            name = format!("{name}-{}", project.repos.len() + 1);
        }
        let index = project.repos.len();
        let id = project.next();
        let lead = format!("lead:{name}");
        project.agents.push(Agent::new(
            id,
            lead.clone(),
            Role::Lead { repo: index },
            project.chief_spec.clone(),
            path.clone(),
        ));
        project.repos.push(Repo {
            name: name.clone(),
            path,
        });
        if let Some(chief) = project.chief().map(|a| a.id) {
            agent_note(
                project,
                chief,
                &format!("A repo was added to the project: `{name}`, team lead `{lead}`."),
            );
        }
        if let Some(settings) = &mut self.settings {
            settings.error = None;
        }
        self.save();
    }

    /// Removes the current project from the app. Files on disk are not touched.
    fn delete_project(&mut self) {
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        if !self.handles.is_empty() {
            settings.error = Some("Stop the running agents first.".to_owned());
            return;
        }
        if !settings.confirm_delete {
            settings.confirm_delete = true;
            return;
        }
        self.state.projects.remove(pi);
        self.state.current = if self.state.projects.is_empty() {
            None
        } else {
            Some(0)
        };
        self.settings = None;
        self.focus = None;
        self.pulses.clear();
        self.selected = self.project().and_then(Project::chief).map(|a| a.id);
        self.save();
    }

    fn edit_form(&mut self, change: impl FnOnce(&mut Form)) -> Task<Message> {
        if let Some(form) = &mut self.form {
            change(form);
        }
        Task::none()
    }

    /// Checks the form and, if it is fine, makes the project with its
    /// orchestrator and one team lead per repo.
    fn create_project(&mut self) {
        let Some(form) = &mut self.form else {
            return;
        };
        let project = match build_project(form) {
            Ok(project) => project,
            Err(error) => {
                form.error = Some(error);
                return;
            }
        };
        let chief_id = project.chief().map(|a| a.id);
        self.state.projects.push(project);
        self.state.current = Some(self.state.projects.len() - 1);
        self.selected = chief_id;
        self.form = None;
        self.save();
    }

    /// The user wrote to the picked agent.
    fn send(&mut self) -> Task<Message> {
        let text = self.input.trim().to_owned();
        let (Some(pi), Some(id)) = (self.state.current, self.selected) else {
            return Task::none();
        };
        if text.is_empty() {
            return Task::none();
        }
        self.input.clear();
        let project = &mut self.state.projects[pi];
        if let Some(agent) = project.agent_mut(id) {
            agent.needs_user = false;
        }
        // An answer from the user clears "Needs you" on that worker's card.
        for card in project.cards.iter_mut().filter(|c| c.worker == id) {
            card.needs_user = false;
            card.fix_attempts = 0;
        }
        project.deliver(id, "user", &text);
        self.after_change(pi)
    }

    /// Recomputes the board, saves, and starts any agent that has mail.
    fn after_change(&mut self, pi: usize) -> Task<Message> {
        if let Some(project) = self.state.projects.get_mut(pi) {
            project.refresh_cards();
        }
        self.save();
        self.pump(pi)
    }

    /// Starts a turn for every free agent that has messages waiting.
    fn pump(&mut self, pi: usize) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let mut running = project.agents.iter().filter(|a| a.busy).count();
        let mut tasks = Vec::new();
        for index in 0..project.agents.len() {
            if running >= project.max_running {
                break;
            }
            let agent = &project.agents[index];
            if agent.busy || !agent.ready || agent.inbox.is_empty() {
                continue;
            }
            let mut prompt = if agent.primed {
                String::new()
            } else {
                prompts::preamble(project, agent)
            };
            let full_access = project.full_access;
            let agent = &mut project.agents[index];
            for note in agent.notes.drain(..) {
                prompt.push_str(&note);
                prompt.push_str("\n\n");
            }
            let mail: Vec<String> = agent.inbox.drain(..).collect();
            prompt.push_str(&mail.join("\n\n"));
            agent.busy = true;
            agent.activity.clear();
            agent.turn_text.clear();
            running += 1;

            let id = agent.id;
            let request = TurnRequest {
                provider: agent.spec.provider,
                model: agent.spec.model.clone(),
                cwd: agent.cwd.clone(),
                session: agent.session.clone(),
                prompt,
                full_access,
            };
            let (task, handle) = Task::run(runner::run(request), move |event| {
                Message::Run(pi, id, event)
            })
            .abortable();
            self.handles.insert((pi, id), handle);
            tasks.push(task);
        }
        project.refresh_cards();
        Task::batch(tasks)
    }

    fn on_run(&mut self, pi: usize, id: AgentId, event: RunEvent) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(agent) = project.agent_mut(id) else {
            return Task::none();
        };
        match event {
            RunEvent::Session(session) => {
                agent.session = Some(session);
                agent.primed = true;
                Task::none()
            }
            RunEvent::Delta(piece) => {
                agent.live.push_str(&piece);
                Task::none()
            }
            RunEvent::Text(text) => {
                agent.live.clear();
                agent.turn_text.push_str(&text);
                agent.turn_text.push('\n');
                let clean = actions::strip(&text);
                if !clean.is_empty() {
                    agent.push(Who::Agent, clean);
                }
                agent.activity = "Thinking".to_owned();
                project.refresh_cards();
                Task::none()
            }
            RunEvent::Tool(line) => {
                agent.live.clear();
                agent.push(Who::Tool, line.clone());
                agent.activity = line;
                project.refresh_cards();
                Task::none()
            }
            RunEvent::Finished { error } => {
                agent.busy = false;
                agent.live.clear();
                agent.activity.clear();
                let text = std::mem::take(&mut agent.turn_text);
                let role = agent.role.clone();
                self.handles.remove(&(pi, id));
                if let Some(error) = error {
                    agent.needs_user = true;
                    agent.push(Who::System, format!("The turn failed: {error}"));
                    for card in project.cards.iter_mut().filter(|c| c.worker == id) {
                        card.needs_user = true;
                        card.needs_label = "Agent error".to_owned();
                    }
                }
                let (found, problems) = actions::parse(&text);
                for problem in problems {
                    agent_note(
                        project,
                        id,
                        &format!(
                            "Your last action block was not valid JSON ({problem}). Nothing in it was done."
                        ),
                    );
                }
                let mut tasks = self.apply_actions(pi, id, found);
                // A worker may just have opened a pull request: look right away.
                if let Role::Worker { repo, .. } = role {
                    tasks.push(self.poll_repo(pi, repo));
                }
                tasks.push(self.after_change(pi));
                Task::batch(tasks)
            }
        }
    }

    /// Carries out what an agent asked for at the end of its turn.
    fn apply_actions(
        &mut self,
        pi: usize,
        from: AgentId,
        found: Vec<Action>,
    ) -> Vec<Task<Message>> {
        let mut tasks = Vec::new();
        for action in found {
            let project = &mut self.state.projects[pi];
            let Some(sender) = project.agent(from) else {
                break;
            };
            let from_name = sender.name.clone();
            let role = sender.role.clone();
            match action {
                Action::Tell { to, text } => {
                    if to.trim().eq_ignore_ascii_case("user") {
                        ask_user(project, from, &text);
                        continue;
                    }
                    match project.resolve(&to) {
                        Some(target) if target != from => {
                            project.deliver(target, &from_name, &text);
                            self.note_pulse(pi, from, target);
                        }
                        _ => {
                            let known = project.addresses();
                            agent_note(
                                project,
                                from,
                                &format!("There is no agent `{to}`. Addresses: {known}."),
                            );
                        }
                    }
                }
                Action::Report { text } => {
                    if let Some(parent) = project.parent_of(from) {
                        project.deliver(parent, &from_name, &text);
                        self.note_pulse(pi, from, parent);
                    }
                }
                Action::AskUser { text } => ask_user(project, from, &text),
                Action::Done { summary } => {
                    if let Role::Worker { card, .. } = role {
                        if let Some(item) = project.cards.iter_mut().find(|c| c.id == card) {
                            item.done = true;
                        }
                        if let Some(parent) = project.parent_of(from) {
                            let text = format!("Task finished. {summary}");
                            project.deliver(parent, &from_name, &text);
                        }
                    }
                }
                Action::Spawn {
                    title,
                    task,
                    branch,
                    model,
                    issue,
                } => {
                    let Role::Lead { repo } = role else {
                        agent_note(project, from, "Only team leads can start workers.");
                        continue;
                    };
                    tasks.push(spawn_worker(
                        project, pi, from, repo, title, task, branch, model, issue,
                    ));
                    if let Some(card) = self.state.projects[pi].cards.last() {
                        self.births.push(Birth {
                            project: pi,
                            lead: from,
                            card: card.id,
                            at: Instant::now(),
                        });
                    }
                }
            }
        }
        tasks
    }

    fn note_pulse(&mut self, pi: usize, from: AgentId, to: AgentId) {
        let Some(project) = self.state.projects.get(pi) else {
            return;
        };
        let role = |id| project.agent(id).map(|a| a.role.clone());
        let pulse = match (role(from), role(to)) {
            (Some(Role::Chief), Some(Role::Lead { .. })) => Some((to, true)),
            (Some(Role::Lead { .. }), Some(Role::Chief)) => Some((from, false)),
            _ => None,
        };
        if let Some((lead, down)) = pulse {
            self.pulses.push(Pulse {
                project: pi,
                lead,
                down,
                at: Instant::now(),
            });
        }
    }

    fn on_worktree(
        &mut self,
        pi: usize,
        card_id: u64,
        result: Result<(), String>,
    ) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(worker) = project
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .map(|c| c.worker)
        else {
            return Task::none();
        };
        match result {
            Ok(()) => {
                if let Some(agent) = project.agent_mut(worker) {
                    agent.ready = true;
                }
            }
            Err(error) => {
                if let Some(agent) = project.agent_mut(worker) {
                    agent.push(
                        Who::System,
                        format!("Could not create the worktree: {error}"),
                    );
                }
                if let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) {
                    card.needs_user = true;
                    card.needs_label = "Worktree failed".to_owned();
                }
            }
        }
        self.after_change(pi)
    }

    fn poll_repo(&self, pi: usize, repo: usize) -> Task<Message> {
        let path = self
            .state
            .projects
            .get(pi)
            .and_then(|project| project.repos.get(repo))
            .map(|r| r.path.clone());
        match path {
            Some(path) => Task::perform(github::list_prs(path), move |result| {
                Message::Prs(pi, repo, result)
            }),
            None => Task::none(),
        }
    }

    /// Asks GitHub about every repo of the project that has cards.
    fn poll_project(&self, pi: usize) -> Task<Message> {
        let Some(project) = self.state.projects.get(pi) else {
            return Task::none();
        };
        let tasks = (0..project.repos.len())
            .filter(|repo| project.cards.iter().any(|c| c.repo == *repo))
            .map(|repo| self.poll_repo(pi, repo));
        Task::batch(tasks)
    }

    fn poll_all(&self) -> Task<Message> {
        Task::batch((0..self.state.projects.len()).map(|pi| self.poll_project(pi)))
    }

    /// New pull request facts arrived: update cards, drop merged ones, and
    /// ask workers to fix failing checks, requested changes and conflicts.
    fn on_prs(&mut self, pi: usize, repo: usize, prs: &[PrInfo]) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let mut merged = Vec::new();
        let mut alerts = Vec::new();
        let max_fix = project.max_fix;
        for card in project.cards.iter_mut().filter(|c| c.repo == repo) {
            let newest = prs
                .iter()
                .filter(|pr| pr.branch == card.branch)
                .max_by_key(|pr| (pr.state == "OPEN", pr.number));
            let Some(pr) = newest else {
                continue;
            };
            if pr.state == "MERGED" {
                merged.push(card.id);
                continue;
            }
            card.pr = Some(pr.clone());
            let (_, label, fixable) = pr.placement();
            if !fixable {
                card.last_alert.clear();
            } else if card.last_alert != label && card.fix_attempts < max_fix {
                card.last_alert = label.clone();
                card.fix_attempts += 1;
                alerts.push((card.worker, pr.number, label));
            }
        }
        for (worker, number, label) in alerts {
            let text = format!(
                "Pull request #{number}: {label}. Look at it with `gh pr checks {number}` and `gh pr view {number} --comments`, fix it on your branch, and push."
            );
            project.deliver(worker, "system", &text);
        }
        for card_id in merged {
            self.remove_card(pi, card_id);
        }
        self.notice = None;
        self.after_change(pi)
    }

    fn merge(&mut self, card_id: u64) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let project = &self.state.projects[pi];
        let target = project
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .and_then(|card| {
                let number = card.pr.as_ref()?.number;
                let path = project.repos.get(card.repo)?.path.clone();
                Some((path, number))
            });
        match target {
            Some((path, number)) => {
                self.notice = Some(format!("Merging #{number}…"));
                Task::perform(github::merge(path, number), move |result| {
                    Message::Merged(pi, result)
                })
            }
            None => Task::none(),
        }
    }

    /// Takes a card and its worker off the board. The worktree folder stays.
    fn remove_card(&mut self, pi: usize, card_id: u64) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let Some(position) = project.cards.iter().position(|c| c.id == card_id) else {
            return;
        };
        let card: Card = project.cards.remove(position);
        project.agents.retain(|a| a.id != card.worker);
        if let Some(handle) = self.handles.remove(&(pi, card.worker)) {
            handle.abort();
        }
        if self.selected == Some(card.worker) && self.state.current == Some(pi) {
            self.selected = self.state.projects[pi].chief().map(|a| a.id);
        }
    }
}

/// Checks the form and builds the project, or says what is wrong.
fn build_project(form: &Form) -> Result<Project, String> {
    let name = form.name.trim().to_owned();
    if name.is_empty() {
        return Err("Give the project a name.".to_owned());
    }
    let mut repos: Vec<Repo> = Vec::new();
    for raw in form
        .repos
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
    {
        let path = PathBuf::from(raw);
        if !path.join(".git").exists() {
            return Err(format!("{raw} is not a git repo (no .git inside)."));
        }
        let folder = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".to_owned());
        let mut repo_name = model::slug(&folder).replace('/', "-");
        if repos.iter().any(|r| r.name == repo_name) {
            repo_name = format!("{repo_name}-{}", repos.len() + 1);
        }
        repos.push(Repo {
            name: repo_name,
            path,
        });
    }
    if repos.is_empty() {
        return Err("Add at least one repo folder.".to_owned());
    }
    let chief_spec = ModelSpec::parse(&form.chief)
        .ok_or("Orchestrator model must look like claude:fable or codex.")?;
    let worker_specs: Vec<ModelSpec> = form
        .workers
        .split(',')
        .filter_map(ModelSpec::parse)
        .collect();
    if worker_specs.is_empty() {
        return Err("Add at least one worker model, such as claude:haiku.".to_owned());
    }

    let mut project = Project {
        name,
        repos,
        agents: Vec::new(),
        cards: Vec::new(),
        chief_spec: chief_spec.clone(),
        worker_specs,
        full_access: form.full_access,
        next_id: 0,
        max_running: 5,
        max_fix: 3,
    };
    let chief_id = project.next();
    let home = project.repos[0].path.clone();
    project.agents.push(Agent::new(
        chief_id,
        "chief".to_owned(),
        Role::Chief,
        chief_spec.clone(),
        home,
    ));
    for index in 0..project.repos.len() {
        let id = project.next();
        let repo = project.repos[index].clone();
        project.agents.push(Agent::new(
            id,
            format!("lead:{}", repo.name),
            Role::Lead { repo: index },
            chief_spec.clone(),
            repo.path,
        ));
    }
    Ok(project)
}

/// Adds a line to the agent's next turn without starting a turn for it.
fn agent_note(project: &mut Project, id: AgentId, text: &str) {
    if let Some(agent) = project.agent_mut(id) {
        agent.notes.push(format!("[from system] {text}"));
        agent.push(Who::System, text);
    }
}

/// An agent needs a human decision: light it up and move its card.
fn ask_user(project: &mut Project, id: AgentId, text: &str) {
    if let Some(agent) = project.agent_mut(id) {
        agent.needs_user = true;
        agent.push(Who::Agent, format!("Needs you: {text}"));
    }
    for card in project.cards.iter_mut().filter(|c| c.worker == id) {
        card.needs_user = true;
        card.needs_label = "Input needed".to_owned();
    }
}

/// A lead asked for a worker: make the card, the agent and the worktree.
#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    project: &mut Project,
    pi: usize,
    lead: AgentId,
    repo: usize,
    title: String,
    task: String,
    branch: Option<String>,
    model: Option<String>,
    issue: Option<u64>,
) -> Task<Message> {
    let Some(repo_info) = project.repos.get(repo).cloned() else {
        return Task::none();
    };
    let card_id = project.next();
    let worker_id = project.next();
    let mut branch = model::slug(branch.as_deref().unwrap_or(&title));
    if project
        .cards
        .iter()
        .any(|c| c.repo == repo && c.branch == branch)
    {
        branch = format!("{branch}-{card_id}");
    }
    // Worktrees live next to the repo, in one shared folder.
    let folder = format!("{}-{}", repo_info.name, branch.replace('/', "-"));
    let worktree = repo_info
        .path
        .parent()
        .unwrap_or(&repo_info.path)
        .join(".sugento-worktrees")
        .join(folder);
    let spec = model
        .as_deref()
        .and_then(ModelSpec::parse)
        .filter(|spec| project.worker_specs.contains(spec))
        .or_else(|| project.worker_specs.first().cloned())
        .unwrap_or_else(|| project.chief_spec.clone());
    let lead_name = project
        .agent(lead)
        .map(|a| a.name.clone())
        .unwrap_or_default();

    let name = format!("worker:{card_id}");
    let mut worker = Agent::new(
        worker_id,
        name.clone(),
        Role::Worker {
            repo,
            card: card_id,
        },
        spec,
        worktree.clone(),
    );
    worker.ready = false;
    worker.inbox.push_back(match issue {
        Some(number) => {
            format!("[from {lead_name}] Your task (issue #{number}): {title}\n\n{task}")
        }
        None => format!("[from {lead_name}] Your task: {title}\n\n{task}"),
    });
    worker.push(Who::From(lead_name), format!("{title}\n\n{task}"));
    project.agents.push(worker);
    project.cards.push(Card {
        id: card_id,
        repo,
        title: title.clone(),
        branch: branch.clone(),
        worktree: worktree.clone(),
        worker: worker_id,
        issue,
        pr: None,
        column: Column::Working,
        label: "Setting up".to_owned(),
        updated: model::now(),
        needs_user: false,
        needs_label: String::new(),
        done: false,
        last_alert: String::new(),
        fix_attempts: 0,
    });
    agent_note(
        project,
        lead,
        &format!("Started `{name}` for \"{title}\" on branch `{branch}`."),
    );
    Task::perform(
        github::add_worktree(repo_info.path, worktree, branch),
        move |result| Message::Worktree(pi, card_id, result),
    )
}
