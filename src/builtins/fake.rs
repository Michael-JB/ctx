//! A builtin for tests: its command prints what it was given, and it
//! records what it is told.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use super::{Builtin, Launch, Place};

pub struct Echo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    CheckoutsAdded(Vec<PathBuf>),
    DirectoryMoved(PathBuf, PathBuf),
}

thread_local! {
    static TOLD: RefCell<Vec<Told>> = const { RefCell::new(Vec::new()) };
}

/// What `Echo` was told on this thread since the last call.
pub fn told() -> Vec<Told> {
    TOLD.with(|told| told.take())
}

impl Builtin for Echo {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn keys(&self) -> &'static [&'static str] {
        &["word"]
    }

    fn command(&self, args: Option<&str>, launch: Launch, place: &Place) -> String {
        let mut words = vec!["echo".to_string()];
        words.extend(args.map(str::to_string));
        match launch {
            Launch::Fresh(values) => words.extend(values.get("word").cloned()),
            Launch::Resume => words.push("again".to_string()),
        }
        words.extend(place.checkouts.iter().map(|dir| dir.display().to_string()));
        words.join(" ")
    }

    fn checkouts_added(&self, checkouts: &[PathBuf]) {
        TOLD.with(|told| {
            told.borrow_mut()
                .push(Told::CheckoutsAdded(checkouts.to_vec()))
        });
    }

    fn directory_moved(&self, from: &Path, to: &Path) {
        TOLD.with(|told| {
            told.borrow_mut()
                .push(Told::DirectoryMoved(from.to_path_buf(), to.to_path_buf()))
        });
    }
}

/// The context directory `/w/feat` with one checkout per repo.
pub fn place(repos: &[&str]) -> Place {
    let dir = PathBuf::from("/w/feat");
    Place {
        checkouts: repos.iter().map(|repo| dir.join(repo)).collect(),
        env_file: dir.join(".ctx/env.sh"),
        dir,
    }
}
