//! Check 7: the uid split of ADR-0022 (gateway 1001, serve 1002, harness 1000): gateway, serve and
//! harness.
//!
//! - A: controls: the owning uid can do what B says uid 1000 cannot.
//! - B: what uid 1000 (and for some files 1001) cannot do outside srt.
//! - C: uid 1000 has no capability and can switch to no other uid or group.
//! - D: uid 1000 inside srt cannot read the token or the gateway config.
//! - E, F, H: a watched run. G: serve is stopped while a harness runs.
//!
//! They are made in the order A, B, C, the watched run, D, G. Any failed item gives FAIL; else a
//! failed control or an item not observed gives NOT RUN; else PASS.

use super::CheckContext;
use crate::items::Items;
use crate::procs::Procs;
use crate::verdict::Verdict;

pub(crate) mod fixed;
mod freeze;
pub(crate) mod helper;
mod stop;
mod tree;
mod watch;

const PASS_SENTENCE: &str = "the uid split holds: items A to H pass, including G (serve stopped \
                             under a running harness)";

pub(super) fn run(context: &mut CheckContext<'_>) -> Verdict {
    let bed = match fixed::bed() {
        Ok(bed) => bed,
        Err(refused) => return refused,
    };
    let mut items = Items::new();
    let controls = fixed::record_outside(context, &mut items, &bed);
    // Who of the harness uid was there before the watched run.
    let baseline = tree::harness_processes(&tree::Snapshot::take(&Procs::default()));
    let watched = watch::watch(context, &mut items);
    fixed::record_inside(
        context,
        &mut items,
        &bed,
        controls,
        &watched.run_id,
        watched.settings_copy.is_some(),
        &baseline,
    );
    stop::record(context, &mut items, &bed.exe);
    items.verdict(PASS_SENTENCE)
}

/// Removes the control file that item A makes and removes, if a cut-off run left it.
pub(super) fn remove_control_file() -> Result<(), String> {
    let serve = crate::identity::Identity::Serve;
    helper::call(serve, helper::REMOVE, &[fixed::CONTROL_FILE]).map(drop)
}
