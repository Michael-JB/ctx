use super::{Source, TIMEOUT};
use crate::contexts::{Checkout, Context};
use crate::forge::{self, PrState};

/// The latest pull request of the checkout's branch.
pub struct Pr;

impl Source for Pr {
    // Stays well inside the forge's API rate limits.
    fn default_interval(&self) -> f64 {
        30.0
    }

    fn value(&self, _ctx: &Context, checkout: Option<&Checkout>) -> Option<String> {
        forge::pr_status(&checkout?.path, TIMEOUT).map(|state| state.word().to_string())
    }

    // Nerd-font glyphs by default, plain Unicode with nerd_font = false.
    fn icon(&self, word: &str, nerd_font: bool) -> Option<&'static str> {
        let state = PrState::from_word(word)?;
        Some(if nerd_font {
            match state {
                PrState::Merged => "\u{f419}",    // nf-oct-git_merge
                PrState::Closed => "\u{f05e}",    // nf-fa-ban
                PrState::Conflicts => "\u{f071}", // nf-fa-warning
                PrState::Failing => "\u{f00d}",   // nf-fa-times
                PrState::Draft => "\u{f040}",     // nf-fa-pencil
                PrState::Pending => "\u{f017}",   // nf-fa-clock_o
                PrState::Ready => "\u{f00c}",     // nf-fa-check
            }
        } else {
            match state {
                PrState::Merged => "◆",
                PrState::Closed => "⊘",
                PrState::Conflicts => "⚠",
                PrState::Failing => "✖",
                PrState::Draft => "✎",
                PrState::Pending => "◌",
                PrState::Ready => "✔",
            }
        })
    }
}
