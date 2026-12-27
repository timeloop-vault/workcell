//! Pod mode's `purge` under a stop signal.

use workcell_live_host::pod_commands::purge;
use workcell_live_host::signal::Stop::Interrupt;

use crate::container_bed::{BLS, Line, builder_of, says};
use crate::fake::OK;
use crate::import::{A, NAME, ls};
use crate::kube::{GET_POD, GET_SECRET, OURS, RM_SECRET};
use crate::pod_bed::{ABSENT, PodUnit};
use crate::pod_rest::{BRM, IN_USE, RM_K3S, RMI, STOPPED, rest};

/// The script of a `purge` on a completed `up`, which a signal interrupts at command `at`: 0 to 6
/// are those of `down`, 7 to 15 the others. What no longer runs is taken out.
fn interrupted(u: &PodUnit, at: usize) -> Vec<Line> {
    let mut down = u.down_script();
    let mut rest = rest(u);
    if let Some(i) = at.checked_sub(7) {
        rest[i].1 = STOPPED;
        // Where the commands for the same thing end: k3s, image, builder, seccomp file.
        let end = [3, 3, 3, 5, 5, 8, 8, 8, 9][i];
        rest.drain(i + 1..end);
    } else {
        down[at].1 = STOPPED;
        match at {
            // The second lookup gets its answer.
            0 => down.insert(1, u.down_script()[0]),
            // The pod stays: no more of the pod step, no unload, and the profile is in use.
            2 | 3 => {
                down.drain(at + 1..4);
                down.pop();
                *rest.last_mut().unwrap() = (IN_USE, says("profiles/spike-bwrap.json"));
            }
            4 => drop(down.remove(5)),
            _ => {}
        }
    }
    [down, rest].concat()
}

/// The script of the `purge` after that one, for what is left.
fn following(u: &PodUnit, at: usize) -> Vec<Line> {
    let mut script = if matches!(at, 2 | 3) {
        u.down_script()[..4].to_vec()
    } else {
        vec![(GET_POD, ABSENT), (GET_POD, ABSENT)]
    };
    if matches!(at, 4 | 5) {
        script.extend([(GET_SECRET, OURS), (RM_SECRET, OK)]);
    } else {
        script.push((GET_SECRET, ABSENT));
    }
    if u.loaded() {
        script.extend(u.down_script().pop());
    }
    if u.work.exists() {
        if matches!(at, 7 | 8) {
            script.extend([ls(&[(NAME, A)]), (RM_K3S, OK), ls(&[])]);
        } else {
            script.extend([ls(&[]), ls(&[])]);
        }
    }
    if matches!(at, 10 | 11) {
        script.extend([u.built(), (RMI, OK)]);
    } else {
        script.extend(u.build_lines(false).into_iter().take(2));
    }
    if matches!(at, 12..=14) {
        script.extend(builder_of("pod", true).into_iter().take(2));
        script.push((BRM, OK));
    } else {
        script.push((BLS, OK));
    }
    if u.world.host.seccomp_node.exists() {
        script.push((IN_USE, OK));
    }
    script
}

#[test]
fn a_stop_signal_at_any_command_of_purge_is_recovered_from() {
    // The command that the signal interrupts; after the last one, it comes before the first.
    for at in 0..=16 {
        let mut u = PodUnit::new();
        u.up();
        let (script, code): (_, u8) = if at == 16 {
            u.pending = Some(Interrupt);
            ([u.down_script(), rest(&u)].concat(), 130)
        } else {
            (interrupted(&u, at), 143)
        };
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, code, "{at}: {}", ran.out);
        let pod_stays = matches!(at, 2 | 3);
        // The records in the work dir are needed for the pod, k3s, the image and the builder.
        assert_eq!(u.work.exists(), pod_stays || matches!(at, 7..=14), "{at}");
        let seccomp = u.world.host.seccomp_node.exists();
        assert_eq!(seccomp, pod_stays || at == 15, "{at}");
        assert_eq!(u.stage().exists(), pod_stays, "{at}");
        assert_eq!(u.has("token-state"), pod_stays, "{at}");
        assert_eq!(u.loaded(), pod_stays || at == 6, "{at}");
        assert!(!u.loaded() || u.world.host.aa_records.exists(), "{at}");

        let script = following(&u, at);
        let ran = u.run(purge, &script);
        assert_eq!(ran.code, 0, "{at}: {}", ran.out);
        let host = &u.world.host;
        for gone in [&host.seccomp_node, &host.aa_records, &u.work, &u.stage()] {
            assert!(!gone.exists(), "{at}: {}", gone.display());
        }
        assert!(!u.loaded(), "{at}");
    }
}
