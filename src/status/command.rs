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
