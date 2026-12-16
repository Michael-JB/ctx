use super::{Source, TIMEOUT};
use crate::contexts::{Checkout, Context};
use crate::proc::{first_line, new_command};

/// A user-configured shell command, run in the checkout. Its status is
/// the first line it prints.
pub struct Command<'a>(pub &'a str);

impl Source for Command<'_> {
    /// Failures (non-zero exit, timeout, missing executable) yield None: the
    /// contract is "produce a status or stay quiet", so a broken or
    /// inapplicable command must not break listings.
    fn value(&self, ctx: &Context, checkout: Option<&Checkout>) -> Option<String> {
        let checkout = checkout?;
        let mut cmd = new_command("sh");
        cmd.args(["-c", self.0])
            .current_dir(&checkout.path)
            .envs(checkout.env(&ctx.name));
        first_line(cmd, TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::lifecycle::fixtures::one_context;

    fn command_status(ctx: &Context, command: &str) -> Option<String> {
        Command(command).value(ctx, ctx.checkouts.first())
    }

    #[test]
    fn command_status_returns_the_first_output_line() {
        let (_env, ctx) = one_context();

        assert_eq!(
            command_status(&ctx, "printf 'working\\nextra'").as_deref(),
            Some("working")
        );
    }

    #[test]
    fn command_status_runs_in_the_checkout() {
        let (_env, ctx) = one_context();

        assert_eq!(
            command_status(&ctx, "cat README.md").as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn command_status_exposes_the_context_in_env() {
        let (_env, ctx) = one_context();

        assert_eq!(
            command_status(&ctx, "echo \"$CTX_REPO/$CTX_NAME\"").as_deref(),
            Some("origin/feat")
        );
    }

    #[test]
    fn command_status_is_bounded_even_when_a_grandchild_holds_the_pipe() {
        // A backgrounded process inherits the provider's stdout; the read
        // must give up at the timeout instead of waiting for its exit.
        let (_env, ctx) = one_context();

        let start = std::time::Instant::now();
        let cell = command_status(&ctx, "sleep 5 & echo working");

        assert_eq!(cell, None);
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "the provider read outlived the timeout"
        );
    }

    #[test]
    fn command_status_swallows_failures_and_silence() {
        let (_env, ctx) = one_context();

        assert_eq!(command_status(&ctx, "cat no-such-file"), None);
        assert_eq!(command_status(&ctx, "true"), None);
    }
}
