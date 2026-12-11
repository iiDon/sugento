//! What the Plan tab shows: its filters and grouping, which issues make the
//! tree, and the issue open in the side panel. Drawing is in `ui/plan.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use iced::Task;

use crate::github::{self, Detail, Issue};
use crate::{App, Message};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Group {
    #[default]
    Parent,
    Release,
    State,
}

/// What the user did on the tab. Repos are named by their folder, so a
/// choice can never land on an issue of another project.
#[derive(Debug, Clone)]
pub enum Msg {
    Search(String),
    Group(Group),
    Priority(Option<String>),
    Area(Option<String>),
    Release(Option<String>),
    HasWorker,
    NeedsYou,
    Closed,
    Newest,
    ClearFilters,
    /// Show or hide the plan and the task queue.
    Overview,
    Fold(PathBuf, u64),
    Show(PathBuf, u64),
    Hide,
    Detail(PathBuf, u64, Result<Detail, String>),
}

/// The text of one issue, as far as it has arrived.
#[derive(Debug, Clone, Default)]
pub struct Talk {
    pub detail: Option<Detail>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct View {
    pub search: String,
    pub group: Group,
    pub priority: Option<String>,
    pub area: Option<String>,
    pub release: Option<String>,
    pub has_worker: bool,
    pub needs_you: bool,
    pub closed: bool,
    /// Newest first instead of the most urgent first.
    pub newest: bool,
    /// The plan and the task queue are unfolded above the issues.
    pub overview: bool,
    /// Parents whose sub-issues are unfolded.
    pub open: HashSet<(PathBuf, u64)>,
    /// The issue in the side panel.
    pub selected: Option<(PathBuf, u64)>,
    pub talks: HashMap<(PathBuf, u64), Talk>,
}

/// Which worker is on an issue.
#[derive(Debug, Clone, Copy, Default)]
pub struct Work {
    pub worker: bool,
    pub needs_you: bool,
}

/// One repo's issues: its place in the project, its folder and the list.
pub type Repo<'a> = (usize, &'a Path, &'a [Issue]);

/// One line of the tree. `repo` is the repo's place in the project.
#[derive(Debug)]
pub struct Line<'a> {
    pub repo: usize,
    pub issue: &'a Issue,
    pub depth: usize,
    /// It has sub-issues to unfold.
    pub parent: bool,
    pub unfolded: bool,
}

#[derive(Debug)]
pub struct Section<'a> {
    pub title: String,
    pub lines: Vec<Line<'a>>,
}

/// The sub-issues of each issue of one repo.
type Children<'a> = HashMap<u64, Vec<&'a Issue>>;

/// The part of a label after `area:`.
pub fn area(issue: &Issue) -> Option<&str> {
    issue.labels.iter().find_map(|l| l.strip_prefix("area:"))
}

/// A priority label such as `P1 now`.
pub fn priority(issue: &Issue) -> Option<&str> {
    let is_priority = |label: &&String| {
        let mut letters = label.chars();
        letters.next() == Some('P')
            && letters.next().is_some_and(|c| c.is_ascii_digit())
            && letters.next().is_none_or(|c| !c.is_alphanumeric())
    };
    issue.labels.iter().find(is_priority).map(String::as_str)
}

/// The most urgent first; issues without a priority last.
fn rank(issue: &Issue) -> (bool, &str) {
    let urgency = priority(issue);
    (urgency.is_none(), urgency.unwrap_or_default())
}

/// Orders version numbers, so `v0.9` comes before `v0.11`. Words go last.
fn version(title: &str) -> (bool, Vec<u64>, String) {
    let numbers: Vec<u64> = title
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect();
    (numbers.is_empty(), numbers, title.to_owned())
}

/// Every different value some issue has, in order: the choices of a filter.
pub fn choices(repos: &[Repo], of: impl Fn(&Issue) -> Option<&str>) -> Vec<String> {
    let mut all: Vec<String> = repos
        .iter()
        .flat_map(|(_, _, list)| list.iter().filter_map(&of))
        .map(str::to_owned)
        .collect();
    all.sort_by_cached_key(|value| version(value));
    all.dedup();
    all
}

fn has_open_pr(issue: &Issue) -> bool {
    issue.pr_states.iter().any(|state| state == "OPEN")
}

impl View {
    fn fold(&mut self, key: (PathBuf, u64)) {
        if !self.open.remove(&key) {
            self.open.insert(key);
        }
    }

    /// Opens the side panel on an issue. Text that is already there shows
    /// while GitHub is asked again.
    fn show(&mut self, key: (PathBuf, u64)) {
        self.talks.entry(key.clone()).or_default().error = None;
        self.selected = Some(key);
    }

    fn arrived(&mut self, key: (PathBuf, u64), found: Result<Detail, String>) {
        let talk = self.talks.entry(key).or_default();
        match found {
            Ok(detail) => {
                talk.detail = Some(detail);
                talk.error = None;
            }
            Err(error) => talk.error = Some(error),
        }
    }

    /// Whether anything narrows the list.
    pub fn filtering(&self) -> bool {
        !self.search.trim().is_empty()
            || self.priority.is_some()
            || self.area.is_some()
            || self.release.is_some()
            || self.has_worker
            || self.needs_you
    }

    fn matches(&self, issue: &Issue, work: Work) -> bool {
        let words = self.search.trim().to_lowercase();
        let same = |wanted: &Option<String>, has: Option<&str>| {
            wanted.as_deref().is_none_or(|wanted| has == Some(wanted))
        };
        (words.is_empty()
            || issue.title.to_lowercase().contains(&words)
            || format!("#{}", issue.number).contains(&words))
            && same(&self.priority, priority(issue))
            && same(&self.area, area(issue))
            && same(&self.release, issue.milestone.as_deref())
            && (!self.has_worker || work.worker)
            && (!self.needs_you || work.needs_you)
    }

    fn compare(&self, a: &Issue, b: &Issue) -> std::cmp::Ordering {
        let urgency = if self.newest {
            std::cmp::Ordering::Equal
        } else {
            rank(a).cmp(&rank(b))
        };
        urgency.then(b.number.cmp(&a.number))
    }

    /// The sections of the list. `work` says who is on an issue.
    pub fn sections<'a>(
        &self,
        repos: &[Repo<'a>],
        work: impl Fn(usize, &Issue) -> Work,
    ) -> Vec<Section<'a>> {
        match self.group {
            Group::Parent => self.tree(repos, &work),
            Group::Release | Group::State => self.flat(repos, &work),
        }
    }

    /// Every matching issue under its release or its state.
    fn flat<'a>(
        &self,
        repos: &[Repo<'a>],
        work: &impl Fn(usize, &Issue) -> Work,
    ) -> Vec<Section<'a>> {
        let mut found: Vec<(usize, &'a Issue)> = repos
            .iter()
            .flat_map(|&(repo, _, list)| list.iter().map(move |issue| (repo, issue)))
            .filter(|&(repo, issue)| {
                (issue.open || self.closed) && self.matches(issue, work(repo, issue))
            })
            .collect();
        found.sort_by(|(_, a), (_, b)| self.compare(a, b));
        // The key of a group gives its place on screen.
        let mut groups = std::collections::BTreeMap::new();
        for (repo, issue) in found {
            let (place, title) = if self.group == Group::Release {
                match issue.milestone.as_deref() {
                    Some(title) => (0, title),
                    None => (1, "No release"),
                }
            } else {
                let now = work(repo, issue);
                if !issue.open {
                    (3, "Done")
                } else if now.needs_you {
                    (0, "Needs you")
                } else if now.worker || issue.sub_done > 0 || has_open_pr(issue) {
                    (1, "In progress")
                } else {
                    (2, "Todo")
                }
            };
            groups
                .entry((place, version(title)))
                .or_insert_with(Vec::new)
                .push(Line {
                    repo,
                    issue,
                    depth: 0,
                    parent: false,
                    unfolded: false,
                });
        }
        groups
            .into_iter()
            .map(|((_, (_, _, title)), lines)| Section { title, lines })
            .collect()
    }

    /// Parents with their sub-issues, then everything else under "Other".
    fn tree<'a>(
        &self,
        repos: &[Repo<'a>],
        work: &impl Fn(usize, &Issue) -> Work,
    ) -> Vec<Section<'a>> {
        let mut sections = Vec::new();
        for &(repo, path, list) in repos {
            let known: HashSet<u64> = list.iter().map(|issue| issue.number).collect();
            let mut children = Children::new();
            let mut top = Vec::new();
            let parent_of: HashMap<u64, u64> = list
                .iter()
                .filter_map(|issue| Some((issue.number, issue.parent?)))
                .filter(|(_, parent)| known.contains(parent))
                .collect();
            // Bad data could make parents go round in a circle. Such issues
            // are listed on their own, so that none of them vanishes.
            let looped = |number: u64| {
                let up = |at: &u64| parent_of.get(at).copied();
                std::iter::successors(up(&number), up)
                    .take(parent_of.len())
                    .any(|at| at == number)
            };
            for issue in list {
                match parent_of
                    .get(&issue.number)
                    .filter(|_| !looped(issue.number))
                {
                    Some(&parent) => children.entry(parent).or_default().push(issue),
                    None => top.push(issue),
                }
            }
            for list in children.values_mut() {
                list.sort_by(|a, b| self.compare(a, b));
                // Open sub-issues before closed ones.
                list.sort_by_key(|issue| !issue.open);
            }
            top.sort_by(|a, b| self.compare(a, b));
            let mut parents = Vec::new();
            let mut others = Vec::new();
            for issue in top {
                let out = if issue.sub_total > 0 || children.contains_key(&issue.number) {
                    &mut parents
                } else {
                    &mut others
                };
                self.branch((repo, path), issue, 0, &children, work, out);
            }
            for (title, lines) in [("", parents), ("Other", others)] {
                if !lines.is_empty() {
                    sections.push(Section {
                        title: title.to_owned(),
                        lines,
                    });
                }
            }
        }
        sections
    }

    /// Adds `issue` and what hangs under it, if any of it is to be shown.
    fn branch<'a>(
        &self,
        (repo, path): (usize, &Path),
        issue: &'a Issue,
        depth: usize,
        children: &Children<'a>,
        work: &impl Fn(usize, &Issue) -> Work,
        out: &mut Vec<Line<'a>>,
    ) {
        /// GitHub allows deeper trees; this also stops a loop in bad data.
        const DEEPEST: usize = 3;
        let mut below = Vec::new();
        if depth < DEEPEST {
            for child in children.get(&issue.number).into_iter().flatten() {
                self.branch((repo, path), child, depth + 1, children, work, &mut below);
            }
        }
        let filtering = self.filtering();
        // Closed sub-issues are part of their parent's story, so they stay.
        let seen = issue.open || self.closed || (depth > 0 && !filtering);
        let wanted = seen && self.matches(issue, work(repo, issue));
        // A finished parent is not kept only for its finished sub-issues.
        let kept = !below.is_empty() && (filtering || below.iter().any(|line| line.issue.open));
        if !wanted && !kept {
            return;
        }
        // A search shows what it found, folded or not.
        let unfolded = !below.is_empty()
            && (filtering || self.open.contains(&(path.to_owned(), issue.number)));
        out.push(Line {
            repo,
            issue,
            depth,
            parent: !below.is_empty(),
            unfolded,
        });
        if unfolded {
            out.append(&mut below);
        }
    }
}

impl App {
    pub(crate) fn plan_input(&mut self, msg: Msg) -> Task<Message> {
        let view = &mut self.plan_view;
        match msg {
            Msg::Search(words) => view.search = words,
            Msg::Group(group) => view.group = group,
            Msg::Priority(value) => view.priority = value,
            Msg::Area(value) => view.area = value,
            Msg::Release(value) => view.release = value,
            Msg::HasWorker => view.has_worker = !view.has_worker,
            Msg::NeedsYou => view.needs_you = !view.needs_you,
            Msg::Closed => view.closed = !view.closed,
            Msg::Newest => view.newest = !view.newest,
            Msg::Overview => view.overview = !view.overview,
            Msg::ClearFilters => {
                view.search.clear();
                view.priority = None;
                view.area = None;
                view.release = None;
                view.has_worker = false;
                view.needs_you = false;
            }
            Msg::Fold(repo, number) => view.fold((repo, number)),
            Msg::Show(repo, number) => {
                view.show((repo.clone(), number));
                if self.demo {
                    // The demo asks nobody, so there is nothing to wait for.
                    let talk = view.talks.entry((repo, number)).or_default();
                    talk.detail.get_or_insert_default();
                } else {
                    return Task::perform(
                        github::issue_detail(repo.clone(), number),
                        move |found| Message::Plan(Msg::Detail(repo.clone(), number, found)),
                    );
                }
            }
            Msg::Hide => view.selected = None,
            Msg::Detail(repo, number, found) => view.arrived((repo, number), found),
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(number: u64, parent: Option<u64>, labels: &[&str]) -> Issue {
        Issue {
            number,
            title: format!("Task {number}"),
            open: true,
            parent,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            ..Issue::default()
        }
    }

    fn sample() -> Vec<Issue> {
        let mut epic = issue(1, None, &["epic"]);
        (epic.sub_total, epic.sub_done) = (2, 1);
        let mut done = issue(2, Some(1), &[]);
        done.open = false;
        let mut urgent = issue(3, Some(1), &["P1 now", "area:chat"]);
        urgent.milestone = Some("v0.11".to_owned());
        let mut loose = issue(4, None, &["P3 later"]);
        loose.milestone = Some("v0.9".to_owned());
        let mut old = issue(5, None, &[]);
        old.open = false;
        vec![epic, done, urgent, loose, old, issue(6, None, &["P2 next"])]
    }

    /// The sections as (title, issue numbers). Issue 3 has a worker that
    /// needs the user.
    fn shown(view: &View, list: &[Issue]) -> Vec<(String, Vec<u64>)> {
        let repos = [(0, Path::new("repo"), list)];
        let work = |_: usize, issue: &Issue| Work {
            worker: issue.number == 3,
            needs_you: issue.number == 3,
        };
        view.sections(&repos, work)
            .into_iter()
            .map(|s| (s.title, s.lines.iter().map(|l| l.issue.number).collect()))
            .collect()
    }

    fn named(title: &str, numbers: &[u64]) -> (String, Vec<u64>) {
        (title.to_owned(), numbers.to_vec())
    }

    #[test]
    fn parents_come_first_and_the_rest_goes_under_other() {
        let list = sample();
        let mut view = View::default();
        assert_eq!(
            shown(&view, &list),
            [named("", &[1]), named("Other", &[6, 4])]
        );
        view.open.insert((PathBuf::from("repo"), 1));
        // Open sub-issues first; the closed one stays under its parent.
        assert_eq!(shown(&view, &list)[0], named("", &[1, 3, 2]));
        view.closed = true;
        view.newest = true;
        assert_eq!(shown(&view, &list)[1], named("Other", &[6, 5, 4]));
    }

    #[test]
    fn a_filter_unfolds_the_parent_of_what_it_finds() {
        let list = sample();
        let one = |change: fn(&mut View)| {
            let mut view = View::default();
            change(&mut view);
            view
        };
        for view in [
            one(|v| v.area = Some("chat".to_owned())),
            one(|v| v.priority = Some("P1 now".to_owned())),
            one(|v| v.release = Some("v0.11".to_owned())),
            one(|v| v.needs_you = true),
            one(|v| v.has_worker = true),
            one(|v| v.search = "#3".to_owned()),
        ] {
            assert_eq!(shown(&view, &list), [named("", &[1, 3])]);
        }
        let none = one(|v| v.search = "nothing like this".to_owned());
        assert!(shown(&none, &list).is_empty());
    }

    #[test]
    fn releases_are_in_version_order() {
        let view = View {
            group: Group::Release,
            ..View::default()
        };
        assert_eq!(
            shown(&view, &sample()),
            [
                named("v0.9", &[4]),
                named("v0.11", &[3]),
                named("No release", &[6, 1]),
            ]
        );
    }

    #[test]
    fn states_start_with_what_needs_the_user() {
        let view = View {
            group: Group::State,
            closed: true,
            ..View::default()
        };
        assert_eq!(
            shown(&view, &sample()),
            [
                named("Needs you", &[3]),
                named("In progress", &[1]),
                named("Todo", &[6, 4]),
                named("Done", &[5, 2]),
            ]
        );
    }

    #[test]
    fn a_finished_epic_is_hidden_until_closed_ones_are_shown() {
        let mut list = vec![
            issue(1, None, &["epic"]),
            issue(2, Some(1), &[]),
            issue(3, Some(1), &[]),
        ];
        list.iter_mut().for_each(|issue| issue.open = false);
        let mut view = View::default();
        assert!(shown(&view, &list).is_empty());
        view.closed = true;
        assert_eq!(shown(&view, &list), [named("", &[1])]);
        // An open sub-issue keeps its closed parent in sight.
        view.closed = false;
        list[1].open = true;
        assert_eq!(shown(&view, &list), [named("", &[1])]);
    }

    #[test]
    fn parents_in_a_circle_are_still_listed() {
        let list = [issue(1, Some(2), &[]), issue(2, Some(1), &[])];
        assert_eq!(shown(&View::default(), &list), [named("Other", &[2, 1])]);
    }

    #[test]
    fn the_panel_keeps_its_text_while_asking_again() {
        let key = (PathBuf::from("repo"), 4);
        let mut view = View::default();
        view.fold(key.clone());
        assert!(view.open.contains(&key));
        view.fold(key.clone());
        assert!(view.open.is_empty());
        view.show(key.clone());
        assert_eq!(view.selected, Some(key.clone()));
        let detail = Detail {
            body: "Text".to_owned(),
            ..Detail::default()
        };
        view.arrived(key.clone(), Ok(detail));
        view.arrived(key.clone(), Err("no such host".to_owned()));
        assert!(view.talks[&key].error.is_some());
        view.show(key.clone());
        let talk = &view.talks[&key];
        assert!(talk.error.is_none());
        assert_eq!(talk.detail.as_ref().unwrap().body, "Text");
    }

    #[test]
    fn show_and_hide_open_and_close_the_panel() {
        let mut app = crate::tests::test_app();
        app.demo = true;
        let key = (PathBuf::from("repo"), 4);
        let _ = app.plan_input(Msg::Show(key.0.clone(), key.1));
        assert_eq!(app.plan_view.selected, Some(key.clone()));
        // The demo asks nobody, so the panel is not left loading.
        assert!(app.plan_view.talks[&key].detail.is_some());
        let _ = app.plan_input(Msg::Hide);
        assert_eq!(app.plan_view.selected, None);
    }

    #[test]
    fn labels_give_priority_and_area() {
        let one = issue(1, None, &["Performance", "P2 next", "area:board"]);
        assert_eq!(priority(&one), Some("P2 next"));
        assert_eq!(area(&one), Some("board"));
        assert_eq!(priority(&issue(1, None, &["P2P"])), None);
    }
}
