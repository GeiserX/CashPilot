//! An update, or another copy of the program: background earning follows it.
//!
//! The helper that runs is one of this version. It is proven, and stopped, in the same way as
//! the one of an earlier version.

use super::helpers::{may_end, own_helpers, stop_own_helpers};
use crate::takeover::{HelperRegistrar, MayEnd, TakeoverContext};

/// What the service manager does for a change of the helper. Tests give their own.
pub trait HelperJob {
    /// `false`: the user has turned the helper off in the system. It stays off.
    fn enabled(&self) -> Result<bool, String>;
    /// Take away what is loaded of an older registration. This ends the process it runs, so
    /// `may_end` must accept that process.
    fn unload(&self, may_end: MayEnd<'_>) -> Result<(), String>;
    /// Start the program that is registered now.
    fn start(&self) -> Result<(), String>;
}

/// Register this program for background earning with `args`, stop the helper that runs, and
/// start this one. `false`: the user has turned the helper off, and nothing was done.
///
/// The registration is written first: when that fails, the helper that runs keeps running.
/// After a step that failed nothing is started.
pub fn replace_own_helper(
    ctx: &TakeoverContext<'_>,
    registrar: &dyn HelperRegistrar,
    job: &dyn HelperJob,
    args: &[String],
) -> Result<bool, String> {
    if !job.enabled()? {
        return Ok(false);
    }
    let helpers = own_helpers(ctx).map_err(|stop| stop.cause)?;
    registrar.rewrite_in_place(ctx.own_exe, args, false)?;
    job.unload(&|pid| may_end(ctx, &helpers, pid, true).map_err(|stop| stop.cause))?;
    stop_own_helpers(ctx, &helpers).map_err(|stop| stop.cause)?;
    job.start().map_err(|e| {
        format!(
            "{e}; background earning is off until the next sign-in, or until you turn it on in Settings"
        )
    })?;
    Ok(true)
}
