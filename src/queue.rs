//! The task queue: a lead plans its tasks once, and the app starts each one
//! when it may. Tasks are known by their GitHub issue number, per repo.

use serde::{Deserialize, Serialize};

use crate::model::{Card, Project, Role};

/// One planned task.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Item {
    pub repo: usize,
    pub issue: u64,
    pub title: String,
    pub task: String,
    pub branch: Option<String>,
    pub model: Option<String>,
    /// Files or folders the task changes.
    pub files: Vec<String>,
    /// Issues that must be merged first.
    pub after: Vec<u64>,
    /// The card of the worker that was started for it.
    pub card: Option<u64>,
    pub merged: bool,
    /// The user cancelled it; it is never started.
    pub cancelled: bool,
}

impl Item {
    pub fn waiting(&self) -> bool {
        self.card.is_none() && !self.merged && !self.cancelled
    }
}

/// A task a worker has now: it is not merged yet.
pub struct Running {
    pub repo: usize,
    pub issue: Option<u64>,
    pub files: Vec<String>,
}

/// How many more workers may start: in total, and per repo.
pub struct Slots {
    pub total: usize,
    pub repo: Vec<usize>,
}

/// Do two file lists share a file? A folder covers everything in it.
fn clash(a: &[String], b: &[String]) -> bool {
    let plain = |path: &String| {
        let path = path.trim().replace('\\', "/").to_lowercase();
        path.trim_start_matches("./")
            .trim_end_matches('/')
            .to_owned()
    };
    let inside = |file: &str, folder: &str| {
        file.strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    a.iter().map(plain).any(|x| {
        b.iter()
            .map(plain)
            .any(|y| x == y || inside(&x, &y) || inside(&y, &x))
    })
}

/// The waiting items that may start now, in queue order. An item that has to
/// wait does not hold back the ones after it.
pub fn next_to_start(
    queue: &[Item],
    running: &[Running],
    merged: &[(usize, u64)],
    free: &Slots,
) -> Vec<Item> {
    let mut start: Vec<Item> = Vec::new();
    let mut total = free.total;
    let mut per_repo = free.repo.clone();
    for item in queue.iter().filter(|item| item.waiting()) {
        let Some(slot) = per_repo.get_mut(item.repo) else {
            continue;
        };
        if total == 0 || *slot == 0 {
            continue;
        }
        let done = |issue: u64| merged.contains(&(item.repo, issue));
        if done(item.issue) || !item.after.iter().all(|issue| done(*issue)) {
            continue;
        }
        // The same issue, or the same files, as a running or just picked task.
        let taken = running
            .iter()
            .filter(|task| task.repo == item.repo)
            .any(|task| task.issue == Some(item.issue) || clash(&task.files, &item.files))
            || start
                .iter()
                .filter(|other| other.repo == item.repo)
                .any(|other| other.issue == item.issue || clash(&other.files, &item.files));
        if taken {
            continue;
        }
        total -= 1;
        *slot -= 1;
        start.push(item.clone());
    }
    start
}

/// `next_to_start` for a project as it is now.
pub fn ready(project: &Project) -> Vec<Item> {
    let running: Vec<Running> = project
        .cards
        .iter()
        .filter(|card| !card.merged)
        .map(|card| Running {
            repo: card.repo,
            issue: card.issue,
            files: project
                .queue
                .iter()
                .find(|item| item.card == Some(card.id))
                .map(|item| item.files.clone())
                .unwrap_or_default(),
        })
        .collect();
    let merged: Vec<(usize, u64)> = project
        .queue
        .iter()
        .filter(|item| item.merged)
        .map(|item| (item.repo, item.issue))
        .chain(
            project
                .cards
                .iter()
                .filter(|card| card.merged)
                .filter_map(|card| Some((card.repo, card.issue?))),
        )
        .collect();
    next_to_start(&project.queue, &running, &merged, &slots(project))
}

/// A worker holds a slot while it works, has mail, or its folder is being
/// made. One that only waits for a review does not.
fn slots(project: &Project) -> Slots {
    let busy: Vec<usize> = project
        .agents
        .iter()
        .filter_map(|agent| {
            let Role::Worker { repo, card } = agent.role else {
                return None;
            };
            // A worker whose worktree failed never starts.
            let failed = !agent.ready && project.cards.iter().any(|c| c.id == card && c.needs_user);
            let holds = agent.busy || !agent.ready || !agent.inbox.is_empty();
            (holds && !failed).then_some(repo)
        })
        .collect();
    Slots {
        total: project.max_running.saturating_sub(busy.len()),
        repo: project
            .repos
            .iter()
            .enumerate()
            .map(|(index, repo)| match repo.max_workers {
                0 => usize::MAX,
                limit => limit.saturating_sub(busy.iter().filter(|r| **r == index).count()),
            })
            .collect(),
    }
}

/// The card of the unmerged task for this issue, if there is one.
pub fn live_card(project: &Project, repo: usize, issue: u64) -> Option<&Card> {
    project
        .cards
        .iter()
        .find(|c| c.repo == repo && c.issue == Some(issue) && !c.merged)
}

/// The refusal for an issue a worker already has.
pub fn taken_note(project: &Project, card: &Card) -> String {
    let worker = project
        .agent(card.worker)
        .map(|a| a.name.as_str())
        .unwrap_or("A worker");
    format!(
        "`{worker}` already works on issue #{}, so nothing new was started. Use `tell` to give it more.",
        card.issue.unwrap_or_default()
    )
}

/// Puts a task in the queue. Queueing a waiting issue again replaces it.
pub fn add(project: &mut Project, item: Item) -> Result<(), String> {
    let (repo, issue) = (item.repo, item.issue);
    if item.after.contains(&issue) {
        return Err(format!("Issue #{issue} cannot come after itself."));
    }
    if let Some(card) = live_card(project, repo, issue) {
        return Err(taken_note(project, card));
    }
    let old = project
        .queue
        .iter()
        .position(|old| old.repo == repo && old.issue == issue);
    match old {
        Some(at) if project.queue[at].cancelled => Err(format!(
            "The user cancelled issue #{issue}, so it was not queued."
        )),
        Some(at) if project.queue[at].merged => Err(format!(
            "Issue #{issue} is already merged, so it was not queued."
        )),
        Some(at) => {
            project.queue[at] = item;
            Ok(())
        }
        None => {
            project.queue.push(item);
            Ok(())
        }
    }
}

/// A worker was started for this issue, by the queue or by `spawn`.
pub fn started(project: &mut Project, repo: usize, issue: u64, card: u64) {
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            item.card = Some(card);
        }
    }
}

/// Remembers a merged issue, also one that was never queued, so tasks that
/// come after it can start even when its card has left the board.
pub fn merged(project: &mut Project, repo: usize, issue: u64, title: &str) {
    let mut known = false;
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            item.merged = true;
            item.task.clear();
            known = true;
        }
    }
    if !known {
        project.queue.push(Item {
            repo,
            issue,
            title: title.to_owned(),
            merged: true,
            ..Item::default()
        });
    }
}

/// The user cancelled the task of this issue.
pub fn cancel(project: &mut Project, repo: usize, issue: u64) {
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            item.cancelled = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(issue: u64, files: &[&str], after: &[u64]) -> Item {
        Item {
            issue,
            files: files.iter().map(|f| (*f).to_owned()).collect(),
            after: after.to_vec(),
            ..Item::default()
        }
    }

    fn running(issue: u64, files: &[&str]) -> Running {
        Running {
            repo: 0,
            issue: Some(issue),
            files: files.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    fn free(total: usize) -> Slots {
        Slots {
            total,
            repo: vec![usize::MAX, usize::MAX],
        }
    }

    fn issues(items: Vec<Item>) -> Vec<u64> {
        items.iter().map(|item| item.issue).collect()
    }

    #[test]
    fn nothing_starts_without_a_free_slot() {
        let queue = [item(1, &[], &[])];
        assert!(next_to_start(&queue, &[], &[], &free(0)).is_empty());
        let full_repo = Slots {
            total: 3,
            repo: vec![0],
        };
        assert!(next_to_start(&queue, &[], &[], &full_repo).is_empty());
        assert_eq!(issues(next_to_start(&queue, &[], &[], &free(1))), [1]);
    }

    #[test]
    fn after_tasks_must_all_be_merged() {
        let queue = [item(3, &[], &[1, 2])];
        assert!(next_to_start(&queue, &[], &[(0, 1)], &free(5)).is_empty());
        // The same number in another repo does not count.
        assert!(next_to_start(&queue, &[], &[(0, 1), (1, 2)], &free(5)).is_empty());
        let merged = [(0, 1), (0, 2)];
        assert_eq!(issues(next_to_start(&queue, &[], &merged, &free(5))), [3]);
    }

    #[test]
    fn a_task_waits_for_one_that_touches_the_same_files() {
        let queue = [item(2, &["src/UI.rs"], &[])];
        for files in [&["src/ui.rs"][..], &["src\\ui.rs"], &["./src/"]] {
            assert!(next_to_start(&queue, &[running(1, files)], &[], &free(5)).is_empty());
        }
        let other = [running(1, &["src/ui", "src/main.rs"])];
        assert_eq!(issues(next_to_start(&queue, &other, &[], &free(5))), [2]);
        // Two waiting tasks do not start together on one file.
        let both = [item(1, &["a.rs"], &[]), item(2, &["a.rs"], &[])];
        assert_eq!(issues(next_to_start(&both, &[], &[], &free(5))), [1]);
    }

    #[test]
    fn an_issue_never_gets_a_second_worker() {
        let queue = [item(1, &[], &[]), item(2, &[], &[]), item(2, &[], &[])];
        let now = [running(1, &[])];
        assert_eq!(issues(next_to_start(&queue, &now, &[], &free(5))), [2]);
        // A merged issue is not started again.
        assert!(next_to_start(&queue[..1], &[], &[(0, 1)], &free(5)).is_empty());
    }

    #[test]
    fn cancelled_and_started_items_stay_put() {
        let mut queue = [item(1, &[], &[]), item(2, &[], &[])];
        queue[0].cancelled = true;
        queue[1].card = Some(9);
        assert!(next_to_start(&queue, &[], &[], &free(5)).is_empty());
    }

    #[test]
    fn the_queue_order_is_kept_and_a_blocked_item_is_skipped() {
        let queue = [
            item(5, &[], &[]),
            item(4, &[], &[99]),
            item(3, &[], &[]),
            item(2, &[], &[]),
        ];
        assert_eq!(issues(next_to_start(&queue, &[], &[], &free(2))), [5, 3]);
    }

    #[test]
    fn a_project_remembers_merged_and_cancelled_issues() {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards.clear();
        project.agents.retain(|a| matches!(a.role, Role::Chief));
        assert!(add(&mut project, item(2, &[], &[1])).is_ok());
        assert!(add(&mut project, item(3, &[], &[3])).is_err());
        assert!(ready(&project).is_empty());
        // Issue 1 was never queued; its merge still counts.
        merged(&mut project, 0, 1, "first");
        assert_eq!(issues(ready(&project)), [2]);
        assert!(add(&mut project, item(1, &[], &[])).is_err());
        cancel(&mut project, 0, 2);
        assert!(ready(&project).is_empty());
        assert!(add(&mut project, item(2, &[], &[])).is_err());
    }

    #[test]
    fn a_saved_item_with_missing_fields_loads() {
        let item: Item = serde_json::from_str("{\"issue\":4}").unwrap();
        assert_eq!(item.issue, 4);
        assert!(item.waiting());
    }
}
