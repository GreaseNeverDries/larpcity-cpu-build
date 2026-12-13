//! `LARP_SETTINGS_SWEEP` (local, measuring only): settings changed by the
//! layer on a timer while the title runs, through the same path as an F10
//! change ([`super::menu::change`]) but never written to `settings.ini`.
//!
//! Why: on this PC (RTX 5070 Ti, i9-9900K) the card is busy all of a frame
//! with the title's passes, and their cost goes by the pass, not by the
//! pixel, so which settings buy frames can only be measured. One start at
//! a fixed spot with the card timers on (`LARP_CARD_TIMES=1`) and a sweep
//! prices every step against the same scene, instead of one start a
//! setting.
//!
//! - `LARP_SETTINGS_SWEEP`: steps separated by `;` or `/`, each a list of
//!   `key=value` separated by `,`, as `settings.ini` spells them (a value is
//!   a choice's text, or `default` for the title's own). Example:
//!   `rt_directional_shadows=low;rt_directional_shadows=default`.
//! - `LARP_SETTINGS_SWEEP_AFTER`: seconds from the hook of the title's
//!   settings manager to the first step (default 300: past the menus and the
//!   load of a save in a measuring start).
//! - `LARP_SETTINGS_SWEEP_SECONDS`: seconds between steps (default 60).
//!
//! Every step is said at INFO ("settings sweep: step ..."), with its time,
//! so a reader of the log splits the card's figures by step. A key that is
//! unknown, a value that is not one of its choices, or an option that takes
//! effect only at the next start is said and left out; the rest of the step
//! goes on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use larp_game::settings::When;

use super::{Pick, QUEUED, state};

/// One `key=value` of a step: the option's index and the pick.
type Change = (usize, Pick);

/// The sweep's steps as the variable spells them: each a list of
/// `(key, value)`. Empty entries are dropped.
fn parse(text: &str) -> Vec<Vec<(String, String)>> {
    text.split([';', '/'])
        .map(|step| {
            step.split(',')
                .filter_map(|pair| {
                    let (k, v) = pair.split_once('=')?;
                    let (k, v) = (k.trim(), v.trim());
                    (!k.is_empty() && !v.is_empty()).then(|| (k.to_owned(), v.to_owned()))
                })
                .collect::<Vec<_>>()
        })
        .filter(|step| !step.is_empty())
        .collect()
}

/// Seconds from the variable `name`, else `default`.
fn seconds(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Starts the sweep's thread once, if `LARP_SETTINGS_SWEEP` asks for one.
/// Called when the title's settings manager is hooked with its update's
/// condition (a change takes effect at once).
pub(super) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    let Ok(text) = std::env::var("LARP_SETTINGS_SWEEP") else { return };
    let steps = parse(&text);
    if steps.is_empty() {
        tracing::warn!("settings sweep: LARP_SETTINGS_SWEEP={text} has no key=value step; nothing is swept");
        return;
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let after = seconds("LARP_SETTINGS_SWEEP_AFTER", 300);
    let every = seconds("LARP_SETTINGS_SWEEP_SECONDS", 60).max(5);
    tracing::info!(
        steps = steps.len(),
        after_s = after,
        every_s = every,
        "settings sweep (LARP_SETTINGS_SWEEP): settings changed on a timer, not written to settings.ini"
    );
    let spawned = std::thread::Builder::new().name("larp-settings-sweep".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(after));
        let total = steps.len();
        for (n, step) in steps.iter().enumerate() {
            let said = apply(step);
            tracing::info!("settings sweep: step {} of {}: {}", n + 1, total, said.join(", "));
            if n + 1 < total {
                std::thread::sleep(Duration::from_secs(every));
            }
        }
        tracing::info!("settings sweep: done ({total} steps)");
    });
    if let Err(e) = spawned {
        tracing::warn!("settings sweep: no thread ({e}); nothing is swept");
    }
}

/// Gives the title one step's changes; returns what was done with each.
fn apply(step: &[(String, String)]) -> Vec<String> {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return vec!["no settings state; nothing changed".to_owned()];
    };
    let mut said = Vec::new();
    let mut changes: Vec<Change> = Vec::new();
    for (key, value) in step {
        let Some(o) = s.opts.iter().position(|o| o.def.key == key) else {
            said.push(format!("{key}: no such option, left out"));
            continue;
        };
        let def = s.opts[o].def;
        let pick = if value.eq_ignore_ascii_case("default") {
            None
        } else if let Some(i) = def.choices.iter().position(|c| c.text.eq_ignore_ascii_case(value)) {
            Some(i)
        } else {
            said.push(format!("{key}={value}: not one of its choices, left out"));
            continue;
        };
        changes.push((o, pick));
    }
    let live = s.live;
    for (o, to) in changes {
        let opt = &mut s.opts[o];
        let def = opt.def;
        let text = to.map_or("default", |i| def.choices[i].text);
        let was = opt.text(opt.running);
        let when = match opt.when(live) {
            When::Now | When::Reset if !def.target.in_block() => {
                opt.running = to;
                super::ours(def.target, to.map(|i| def.choices[i].value));
                "by the layer"
            }
            When::Now | When::Reset => {
                opt.queued = Some(to);
                QUEUED.store(true, Ordering::Release);
                "to the title"
            }
            When::Start(_) => {
                said.push(format!("{}={text}: only at the next start, left out", def.key));
                continue;
            }
        };
        said.push(format!("{} {was} -> {text} ({when})", def.key));
    }
    said
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn steps_are_split_by_semicolon_and_pairs_by_comma() {
        let steps = parse(" a=low , b=default ;/ c=on;bad;=x;d= ");
        assert_eq!(
            steps,
            vec![
                vec![("a".to_owned(), "low".to_owned()), ("b".to_owned(), "default".to_owned())],
                vec![("c".to_owned(), "on".to_owned())],
            ]
        );
        assert!(parse("").is_empty());
    }
}
