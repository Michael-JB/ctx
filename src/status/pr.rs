use std::time::Duration;

use super::Source;
use crate::contexts::{Checkout, Context};
use crate::forge;

/// The latest pull request of the checkout's branch.
pub struct GitHub;

impl Source for GitHub {
    // Stays well inside the forge's API rate limits.
    fn default_interval(&self) -> f64 {
        30.0
    }

    fn value(&self, _ctx: &Context, checkout: Option<&Checkout>) -> Option<String> {
        forge::pr_status(&checkout?.path, TIMEOUT)
    }

    // Nerd-font glyphs by default, plain Unicode with nerd_font = false.
    fn icon(&self, word: &str, nerd_font: bool) -> Option<&'static str> {
        if nerd_font {
            match word {
                "merged" => Some("\u{f419}"),    // nf-oct-git_merge
                "closed" => Some("\u{f05e}"),    // nf-fa-ban
                "conflicts" => Some("\u{f071}"), // nf-fa-warning
                "failing" => Some("\u{f00d}"),   // nf-fa-times
                "draft" => Some("\u{f040}"),     // nf-fa-pencil
                "pending" => Some("\u{f017}"),   // nf-fa-clock_o
                "ready" => Some("\u{f00c}"),     // nf-fa-check
                _ => None,
            }
        } else {
            match word {
                "merged" => Some("◆"),
                "closed" => Some("⊘"),
                "conflicts" => Some("⚠"),
                "failing" => Some("✖"),
                "draft" => Some("✎"),
                "pending" => Some("◌"),
                "ready" => Some("✔"),
                _ => None,
            }
        }
    }
}

const TIMEOUT: Duration = Duration::from_secs(2);
