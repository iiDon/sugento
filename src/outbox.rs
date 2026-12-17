//! What agents asked for or were told, saved until it is done, so a restart
//! loses nothing and does nothing twice.
//!
//! An action is stored the moment the app reads it and taken out in the same
//! save that records what it did. Messages in a prompt stay in `Agent::unsent`
//! until the tool answers.

use iced::Task;
use serde::{Deserialize, Serialize};

use crate::actions::{Action, CallKey};
use crate::model::{Agent, AgentId, Role};

/// The notes and messages of a turn.
pub type Unsent = (Vec<String>, Vec<String>);

/// One action that is still to be carried out.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Pending {
    /// Counts up per agent and is never used again.
    pub id: u64,
    pub action: Action,
    /// Missing in files saved by an older version.
    #[serde(default)]
    pub key: Option<CallKey>,
}

/// An agent's actions that are still to be carried out.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Outbox {
    next: u64,
    pending: Vec<Pending>,
}

impl Outbox {
    /// Stores the calls that are not waiting already, so a block that arrives
    /// twice has one effect. True when something was added.
    pub fn store(&mut self, found: Vec<(CallKey, Action)>) -> bool {
        let before = self.pending.len();
        for (key, action) in found {
            if self.pending.iter().all(|p| p.key != Some(key)) {
                self.next += 1;
                self.pending.push(Pending {
                    id: self.next,
                    action,
                    key: Some(key),
                });
            }
        }
        self.pending.len() > before
    }

    /// What is still to be carried out, left where it is.
    pub fn waiting(&self) -> impl Iterator<Item = &Action> {
        self.pending.iter().map(|p| &p.action)
    }

    /// Takes everything out to carry it out, in the order it arrived. The
    /// caller saves only after that.
    pub fn take(&mut self) -> Vec<Action> {
        self.pending.drain(..).map(|p| p.action).collect()
    }

    /// Drops what is waiting: the turn was stopped or will be run again.
    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

/// Names a `spawn` call by what it says, the same on every run of the app.
pub fn spawn_print(title: &str, task: &str, branch: Option<&str>, issue: Option<u64>) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let parts = [title, task, branch.unwrap_or(""), &format!("{issue:?}")];
    for byte in parts.join("\u{1f}").bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    hash
}

/// Puts a prompt the tool never got back in front of what waits now.
pub fn put_back(agent: &mut Agent) {
    if let Some((notes, mail)) = agent.unsent.take() {
        agent.notes.splice(0..0, notes);
        for message in mail.into_iter().rev() {
            agent.inbox.push_front(message);
        }
    }
}

impl crate::App {
    /// A spawn that ran before the app closed must not run again: drop it when
    /// a live card was started by the very same call, and tell the lead. An
    /// issue that is taken is refused later, by `apply_action`. Mail stays.
    fn without_repeated_spawns(
        &mut self,
        pi: usize,
        from: AgentId,
        found: Vec<Action>,
    ) -> Vec<Action> {
        let project = &mut self.state.projects[pi];
        let Some(Role::Lead { repo }) = project.agent(from).map(|a| a.role.clone()) else {
            return found;
        };
        let mut kept = Vec::new();
        for action in found {
            let holder = match &action {
                Action::Spawn {
                    title,
                    task,
                    branch,
                    issue,
                    ..
                } => crate::queue::live_spawn(
                    project,
                    repo,
                    spawn_print(title, task, branch.as_deref(), *issue),
                )
                .map(|card| (card.id, card.branch.clone())),
                _ => None,
            };
            match holder {
                Some((card, branch)) => {
                    let note = format!(
                        "A `spawn` saved before the restart was not run again: card {card} (branch `{branch}`) already holds it."
                    );
                    crate::agent_note(project, from, &note);
                }
                None => kept.push(action),
            }
        }
        kept
    }

    /// Finishes what was cut off when the app closed. Call once at the start.
    pub(crate) fn recover(&mut self) -> Task<crate::Message> {
        let mut tasks = Vec::new();
        for pi in 0..self.state.projects.len() {
            let mut waiting: Vec<AgentId> = Vec::new();
            let mut changed = false;
            let project = &mut self.state.projects[pi];
            for agent in &mut project.agents {
                changed |= agent.unsent.is_some();
                put_back(agent);
                // Whatever was said before now has had its turn: no old
                // message of the user starts the first turn of this run.
                agent.turn_mark = agent.last_entry;
                if !agent.outbox.pending.is_empty() {
                    waiting.push(agent.id);
                }
            }
            // A worker whose folder was still being made would wait forever.
            for card in project.cards.iter().filter(|c| !c.merged) {
                let unready = project.agent(card.worker).is_some_and(|a| {
                    matches!(a.role, Role::Worker { .. }) && !a.ready && a.error.is_empty()
                });
                let Some(repo) = project.repos.get(card.repo).filter(|_| unready) else {
                    continue;
                };
                let id = card.id;
                tasks.push(Task::perform(
                    crate::github::add_worktree(
                        repo.path.clone(),
                        card.worktree.clone(),
                        card.branch.clone(),
                        crate::seed::Job::for_repo(repo, project.full_access),
                        None,
                    ),
                    move |result| crate::Message::Worktree(pi, id, result),
                ));
            }
            changed |= !waiting.is_empty();
            for id in waiting {
                let found = match self.state.projects[pi].agent_mut(id) {
                    Some(agent) => agent.outbox.take(),
                    None => continue,
                };
                let found = self.without_repeated_spawns(pi, id, found);
                tasks.extend(self.apply_actions(pi, id, found));
            }
            if changed {
                tasks.push(self.after_change(pi));
            }
        }
        Task::batch(tasks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::State;
    use crate::runner::RunEvent;
    use crate::{App, Message};

    const BLOCK: &str = "```sugento\n[{\"do\":\"report\",\"text\":\"ready\"}]\n```";

    /// An app with one project, and its lead in the middle of a turn.
    fn app_with_busy_lead() -> (App, AgentId) {
        let mut app = crate::tests::test_app();
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.cwd = Default::default();
        }
        let lead = project.lead_of(0).unwrap().id;
        app.state.projects = vec![project];
        app.state.current = Some(0);
        app.state.projects[0].deliver(lead, "user", "go");
        let _ = app.after_change(0);
        (app, lead)
    }

    fn run(app: &mut App, id: AgentId, event: RunEvent) {
        let number = app.turns[&(0, id)].number;
        let _ = app.update(Message::Run(0, id, number, event));
    }

    /// Closes the app and starts it again from what it would have saved.
    fn restart(app: &App) -> App {
        let saved = serde_json::to_string(&app.state).unwrap();
        let mut app = crate::tests::test_app();
        app.state = serde_json::from_str::<State>(&saved).unwrap();
        let _ = app.recover();
        app
    }

    /// How often the orchestrator was given the lead's report, waiting or
    /// already in a turn.
    fn reports(app: &App) -> usize {
        let chief = app.state.projects[0].chief().unwrap();
        chief
            .transcript
            .iter()
            .filter(|entry| entry.text == "ready")
            .count()
    }

    #[test]
    fn an_action_stored_before_a_crash_runs_once_after_the_restart() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        assert_eq!(reports(&app), 0);
        let app = restart(&app);
        assert_eq!(reports(&app), 1);
        assert_eq!(reports(&restart(&app)), 1);
    }

    #[test]
    fn an_action_that_ran_does_not_run_again_after_a_restart() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        run(&mut app, lead, RunEvent::Finished { error: None });
        assert_eq!(reports(&app), 1);
        assert_eq!(reports(&restart(&app)), 1);
    }

    #[test]
    fn the_same_block_twice_has_one_effect() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        run(&mut app, lead, RunEvent::Finished { error: None });
        assert_eq!(reports(&app), 1);
    }

    /// How often the orchestrator was sent `text` by this lead.
    fn told(app: &App, text: &str) -> usize {
        let chief = app.state.projects[0].chief().unwrap();
        let entries = chief.transcript.iter();
        entries.filter(|entry| entry.text == text).count()
    }

    #[test]
    fn two_equal_tells_in_one_turn_both_arrive() {
        let tell = r#"{"do":"tell","to":"chief","text":"ok"}"#;
        let one_block = format!("```sugento\n[{tell},{tell}]\n```");
        let two_blocks = format!("```sugento\n[{tell}]\n```\n```sugento\n{tell}\n```");
        for reply in [one_block, two_blocks] {
            let (mut app, lead) = app_with_busy_lead();
            let before = told(&app, "ok");
            run(&mut app, lead, RunEvent::Text(reply.clone()));
            // The same text again names the same calls.
            run(&mut app, lead, RunEvent::Text(reply.clone()));
            run(&mut app, lead, RunEvent::Finished { error: None });
            assert_eq!(told(&app, "ok") - before, 2, "{reply}");
        }
    }

    #[test]
    fn a_replay_after_a_restart_applies_nothing_twice() {
        let tell = r#"{"do":"tell","to":"chief","text":"ok"}"#;
        let (mut app, lead) = app_with_busy_lead();
        let before = told(&app, "ok");
        let reply = format!("```sugento\n[{tell},{tell}]\n```");
        run(&mut app, lead, RunEvent::Text(reply));
        let app = restart(&app);
        assert_eq!(told(&app, "ok") - before, 2);
        assert_eq!(told(&restart(&restart(&app)), "ok") - before, 2);
    }

    #[test]
    fn an_outbox_saved_without_keys_loads() {
        let saved = r#"{"next":1,"pending":[{"id":1,"action":{"do":"report","text":"x"}}]}"#;
        let mut outbox: Outbox = serde_json::from_str(saved).unwrap();
        assert_eq!(outbox.take(), [Action::Report { text: "x".into() }]);
    }

    #[test]
    fn a_stop_drops_the_actions_of_the_turn() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        app.stop_by_user(0, lead);
        assert_eq!(reports(&restart(&app)), 0);
    }

    #[test]
    fn mail_the_tool_never_got_is_offered_again() {
        let (app, lead) = app_with_busy_lead();
        let app = restart(&app);
        let agent = app.state.projects[0].agent(lead).unwrap();
        // It went straight into a new turn.
        let (_, mail) = agent.unsent.clone().unwrap();
        assert_eq!(mail[0], "[from user] go");
    }

    #[test]
    fn mail_the_tool_got_is_not_offered_again() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Session("s".to_owned()));
        let app = restart(&app);
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(agent.inbox.is_empty() && agent.unsent.is_none());
    }

    #[test]
    fn answers_link_to_their_mail_across_a_restart() {
        let (mut app, lead) = app_with_busy_lead();
        let asked = app.state.projects[0]
            .agent(lead)
            .unwrap()
            .heard_from("user");
        assert!(asked.is_some());
        run(&mut app, lead, RunEvent::Text(format!("On it.\n{BLOCK}")));
        // The report is still waiting when the app closes.
        let app = restart(&app);
        let project = &app.state.projects[0];
        let said = |id: AgentId, text: &str| {
            let entries = &project.agent(id).unwrap().transcript;
            let found = entries.iter().rev().find(|e| e.text == text).unwrap();
            (found.mail, found.reply_to)
        };
        // The reply to the user quotes the user's message.
        assert_eq!(said(lead, "On it."), (None, asked));
        // The orchestrator never wrote to the lead, so nothing is answered.
        let chief = project.chief().unwrap().id;
        let (mail, reply_to) = said(chief, "ready");
        assert!(mail > asked);
        assert_eq!(reply_to, None);
    }

    #[test]
    fn a_report_answers_the_mail_that_started_the_turn() {
        let (mut app, lead) = app_with_busy_lead();
        app.state.projects[0].deliver(lead, "chief", "How is it?");
        let asked = app.state.projects[0].last_mail;
        run(&mut app, lead, RunEvent::Finished { error: None });
        // The question started the next turn.
        run(&mut app, lead, RunEvent::Text(BLOCK.to_owned()));
        run(&mut app, lead, RunEvent::Finished { error: None });
        let chief = app.state.projects[0].chief().unwrap();
        let report = chief.transcript.iter().rev().find(|e| e.text == "ready");
        assert_eq!(report.unwrap().reply_to, Some(asked));
    }

    #[test]
    fn data_saved_by_an_older_version_has_nothing_waiting() {
        let state: State = serde_json::from_str(include_str!("testdata/state-0.10.13.json"))
            .expect("old data loads");
        for agent in &state.projects[0].agents {
            assert!(agent.unsent.is_none());
            assert!(agent.outbox.pending.is_empty());
        }
    }

    #[test]
    fn a_restart_does_not_start_a_user_stopped_agent_from_old_mail() {
        let (mut app, lead) = app_with_busy_lead();
        let chief = app.state.projects[0].chief().unwrap().id;
        let tell = format!(
            "```sugento\n[{{\"do\":\"tell\",\"to\":\"{}\",\"text\":\"hi\"}}]\n```",
            app.state.projects[0].agent(chief).unwrap().name
        );
        run(&mut app, lead, RunEvent::Text(tell));
        app.state.projects[0]
            .agent_mut(chief)
            .unwrap()
            .stopped_by_user = true;
        let app = restart(&app);
        let agent = app.state.projects[0].agent(chief).unwrap();
        assert!(!app.turns.contains_key(&(0, chief)));
        assert!(agent.inbox.iter().any(|m| m.contains("hi")));
    }

    /// The app as after a crash: `spawn` ran, and its entry is still waiting.
    fn replay_of(app: &App, lead: AgentId, spawn: &str) -> App {
        let mut crashed = crate::tests::test_app();
        crashed.state = serde_json::from_str(&serde_json::to_string(&app.state).unwrap()).unwrap();
        let (found, _) = crate::actions::parse_calls(spawn);
        let agent = crashed.state.projects[0].agent_mut(lead).unwrap();
        agent.outbox.store(found);
        let _ = crashed.recover();
        crashed
    }

    fn spawn_text(title: &str, issue: &str) -> String {
        format!(
            "```sugento\n[{{\"do\":\"spawn\",\"title\":\"{title}\",\"task\":\"t\",\"issue\":{issue}}}]\n```"
        )
    }

    #[test]
    fn a_spawn_replayed_after_a_restart_does_not_duplicate() {
        for issue in ["7", "null"] {
            let (mut app, lead) = app_with_busy_lead();
            let spawn = spawn_text("Fix it", issue);
            run(&mut app, lead, RunEvent::Text(spawn.clone()));
            run(&mut app, lead, RunEvent::Finished { error: None });
            let before = app.state.projects[0].cards.len();
            let crashed = replay_of(&app, lead, &spawn);
            assert_eq!(crashed.state.projects[0].cards.len(), before, "{issue}");
        }
    }

    #[test]
    fn a_replay_of_a_spawn_whose_branch_got_a_suffix_is_dropped_with_a_note() {
        let (mut app, lead) = app_with_busy_lead();
        // A first card owns `fix-it`, so the second run gets `fix-it-<id>`.
        let first = spawn_text("Fix it", "null");
        let second = spawn_text("Fix it", "9");
        run(&mut app, lead, RunEvent::Text(first.clone()));
        run(&mut app, lead, RunEvent::Text(second.clone()));
        run(&mut app, lead, RunEvent::Finished { error: None });
        let cards = &app.state.projects[0].cards;
        assert!(cards.last().unwrap().branch.starts_with("fix-it-"));
        let before = cards.len();
        let crashed = replay_of(&app, lead, &second);
        let project = &crashed.state.projects[0];
        assert_eq!(project.cards.len(), before);
        let held = project.cards.last().unwrap();
        let lead = project.agent(lead).unwrap();
        let said = |text: &str| {
            lead.transcript
                .iter()
                .filter(|e| e.text.contains(text))
                .count()
        };
        assert_eq!(
            said(&format!("card {} (branch `{}`)", held.id, held.branch)),
            1
        );
    }

    #[test]
    fn a_spawn_that_never_ran_is_not_dropped_for_a_card_with_the_same_title() {
        let (mut app, lead) = app_with_busy_lead();
        run(&mut app, lead, RunEvent::Text(spawn_text("Fix it", "null")));
        run(&mut app, lead, RunEvent::Finished { error: None });
        let before = app.state.projects[0].cards.len();
        // Same title, different task: another call, so it runs.
        let other = spawn_text("Fix it", "12");
        let crashed = replay_of(&app, lead, &other);
        assert_eq!(crashed.state.projects[0].cards.len(), before + 1);
    }
}
