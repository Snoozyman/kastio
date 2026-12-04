// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes the cast's output device the system default for as long as the cast
//! runs, and puts the user's choice back afterwards.
//!
//! The choice lives in PipeWire's "default" metadata under
//! `default.configured.audio.sink`, which is what desktop sound settings and
//! `wpctl set-default` write; the session manager then moves every stream that
//! follows the default. If the cast dies without restoring, the session
//! manager falls back to another output as soon as ours disappears.
//!
//! WirePlumber moves apps playing to the default output along with the
//! default (`linking.follow-default-target`, on by default). So each app
//! already playing gets a `target.object` in the metadata while the cast
//! runs: the cast's output with `move_playing`, otherwise the output it plays
//! to now, which keeps it there. Each is put back when the cast ends.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::metadata::{Metadata, MetadataListener};
use pw::types::ObjectType;

/// The metadata key the user's chosen output is stored under.
const KEY: &str = "default.configured.audio.sink";
/// The per-stream metadata key naming the output a stream plays to.
const TARGET: &str = "target.object";
/// The node class of an app playing sound.
const PLAYBACK: &str = "Stream/Output/Audio";
/// The value type the session manager writes.
const JSON: &str = "Spa:String:JSON";

/// What `KEY` held before the cast: its type and value, both unset when the
/// user never picked an output.
type Saved = (Option<String>, Option<String>);

/// A link's output node (the app) and input node (the device it plays to).
type Link = (u32, u32);

/// Where each playing app without a target of its own plays now, as the
/// device's node name, so it can be kept there while the default moves. Apps
/// that are not linked yet, or play to `node` already, are left alone.
fn current_outputs(
    streams: &BTreeSet<u32>,
    targets: &BTreeMap<u32, Saved>,
    links: &BTreeMap<u32, Link>,
    names: &BTreeMap<u32, String>,
    node: &str,
) -> Vec<(u32, String)> {
    streams
        .iter()
        .filter(|id| targets.get(id).is_none_or(|t| t.1.is_none()))
        .filter_map(|&id| {
            let (_, device) = links.values().find(|(app, _)| *app == id)?;
            let name = names.get(device)?;
            (name != node).then(|| (id, name.clone()))
        })
        .collect()
}

/// The value naming `node` as the default output.
fn value_for(node: &str) -> String {
    // Node names are ours and plain ASCII; no escaping is needed.
    format!("{{ \"name\": \"{node}\" }}")
}

/// True when `value` already names `node`: a cast that died without
/// restoring left it behind, and putting it back would be wrong.
fn names(value: &str, node: &str) -> bool {
    value.contains(&format!("\"{node}\""))
}

/// The default output while the cast holds it. Call [`DefaultSink::restore`]
/// before the main loop goes away.
pub struct DefaultSink {
    metadata: Rc<RefCell<Option<Metadata>>>,
    saved: Saved,
    /// Streams given a target for the cast, with the target each had before.
    moved: Vec<(u32, Saved)>,
    /// Playback streams that still exist; the ones that ended are not touched.
    streams: Rc<RefCell<BTreeSet<u32>>>,
    /// Every link, with the node it feeds, and the cast's output node id.
    links: Rc<RefCell<BTreeMap<u32, Link>>>,
    output: Rc<Cell<Option<u32>>>,
    _listeners: Rc<RefCell<Vec<MetadataListener>>>,
    _registry: (pw::registry::RegistryRc, pw::registry::Listener),
}

/// What a moved stream's target is set back to: what it had, unless that
/// was our own output (left over from a cast that died), which is cleared.
fn previous_target(had: Option<&Saved>, node: &str) -> Saved {
    match had {
        Some(saved) if saved.1.as_deref().is_some_and(|v| v != node) => saved.clone(),
        _ => (None, None),
    }
}

/// How long the cast waits, when it ends, for apps to leave its output.
const LEAVE_WAIT: Duration = Duration::from_secs(2);
/// How often it checks.
const LEAVE_POLL: Duration = Duration::from_millis(50);

/// Runs the loop for `duration`.
fn run_for(mainloop: &pw::main_loop::MainLoopRc, duration: Duration) {
    let quit = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| quit.quit());
    // A timer that cannot be armed would hang the loop; skip the wait instead.
    if timer
        .update_timer(Some(duration), None)
        .into_result()
        .is_ok()
    {
        mainloop.run();
    }
}

/// Runs the loop until the server has answered everything sent so far.
fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<(), String> {
    let done = Rc::new(Cell::new(false));
    let pending = core.sync(0).map_err(|e| e.to_string())?;
    let flag = done.clone();
    let quit = mainloop.clone();
    let _listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                flag.set(true);
                quit.quit();
            }
        })
        .register();
    while !done.get() {
        mainloop.run();
    }
    Ok(())
}

impl DefaultSink {
    /// Makes the node named `node` the default output and, with
    /// `move_playing`, moves the apps already playing to it. `None` when the
    /// server has no "default" metadata (no session manager): the output then
    /// stays a choice the user makes by hand.
    pub fn claim(
        mainloop: &pw::main_loop::MainLoopRc,
        core: &pw::core::CoreRc,
        node: &str,
        move_playing: bool,
    ) -> Result<Option<Self>, String> {
        let registry = core.get_registry_rc().map_err(|e| e.to_string())?;
        let metadata: Rc<RefCell<Option<Metadata>>> = Rc::new(RefCell::new(None));
        let listeners: Rc<RefCell<Vec<MetadataListener>>> = Rc::new(RefCell::new(Vec::new()));
        let current: Rc<RefCell<Saved>> = Rc::new(RefCell::new((None, None)));
        let streams: Rc<RefCell<BTreeSet<u32>>> = Rc::new(RefCell::new(BTreeSet::new()));
        let targets: Rc<RefCell<BTreeMap<u32, Saved>>> = Rc::new(RefCell::new(BTreeMap::new()));

        let found = metadata.clone();
        let kept = listeners.clone();
        let seen = current.clone();
        let seen_targets = targets.clone();
        let playing = streams.clone();
        let ended = streams.clone();
        let links: Rc<RefCell<BTreeMap<u32, Link>>> = Rc::new(RefCell::new(BTreeMap::new()));
        let output: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
        let (seen_links, gone_links, own) = (links.clone(), links.clone(), output.clone());
        let node_names: Rc<RefCell<BTreeMap<u32, String>>> = Rc::new(RefCell::new(BTreeMap::new()));
        let (seen_names, gone_names) = (node_names.clone(), node_names.clone());
        let own_name = node.to_owned();
        let weak = registry.downgrade();
        let registry_listener = registry
            .add_listener_local()
            .global_remove(move |id| {
                ended.borrow_mut().remove(&id);
                gone_links.borrow_mut().remove(&id);
                gone_names.borrow_mut().remove(&id);
            })
            .global(move |global| {
                let prop = |key| global.props.and_then(|p| p.get(key));
                if global.type_ == ObjectType::Link {
                    let end = |key| prop(key).and_then(|v: &str| v.parse().ok());
                    if let (Some(app), Some(device)) =
                        (end("link.output.node"), end("link.input.node"))
                    {
                        seen_links.borrow_mut().insert(global.id, (app, device));
                    }
                    return;
                }
                if global.type_ == ObjectType::Node
                    && let Some(name) = prop("node.name")
                {
                    seen_names.borrow_mut().insert(global.id, name.to_owned());
                }
                if global.type_ == ObjectType::Node && prop("node.name") == Some(own_name.as_str())
                {
                    own.set(Some(global.id));
                    return;
                }
                let is_playback = global.type_ == ObjectType::Node
                    && global
                        .props
                        .is_some_and(|p| p.get("media.class") == Some(PLAYBACK));
                if is_playback {
                    playing.borrow_mut().insert(global.id);
                    return;
                }
                let is_default = global.type_ == ObjectType::Metadata
                    && global
                        .props
                        .is_some_and(|p| p.get("metadata.name") == Some("default"));
                if !is_default || found.borrow().is_some() {
                    return;
                }
                let Some(registry) = weak.upgrade() else {
                    return;
                };
                let Ok(bound) = registry.bind::<Metadata, _>(global) else {
                    return;
                };
                let seen = seen.clone();
                let seen_targets = seen_targets.clone();
                let listener = bound
                    .add_listener_local()
                    .property(move |subject, key, type_, value| {
                        let entry = (type_.map(str::to_owned), value.map(str::to_owned));
                        if subject == 0 && key == Some(KEY) {
                            *seen.borrow_mut() = entry;
                        } else if key == Some(TARGET) {
                            seen_targets.borrow_mut().insert(subject, entry);
                        }
                        0
                    })
                    .register();
                kept.borrow_mut().push(listener);
                *found.borrow_mut() = Some(bound);
            })
            .register();
        // The first roundtrip lists the globals and binds the metadata; the
        // second delivers its current properties.
        roundtrip(mainloop, core)?;
        roundtrip(mainloop, core)?;

        if metadata.borrow().is_none() {
            return Ok(None);
        }
        let mut saved = current.borrow().clone();
        if saved.1.as_deref().is_some_and(|v| names(v, node)) {
            saved = (None, None);
        }
        let mut moved = Vec::new();
        if let Some(meta) = metadata.borrow().as_ref() {
            if move_playing {
                for &id in streams.borrow().iter() {
                    let before = previous_target(targets.borrow().get(&id), node);
                    meta.set_property(id, TARGET, None, Some(node));
                    moved.push((id, before));
                }
            } else {
                let kept = current_outputs(
                    &streams.borrow(),
                    &targets.borrow(),
                    &links.borrow(),
                    &node_names.borrow(),
                    node,
                );
                for (id, device) in kept {
                    meta.set_property(id, TARGET, None, Some(&device));
                    moved.push((id, (None, None)));
                }
            }
        }
        // The apps' targets land before the default moves, so none follows it.
        roundtrip(mainloop, core)?;
        if let Some(meta) = metadata.borrow().as_ref() {
            meta.set_property(0, KEY, Some(JSON), Some(&value_for(node)));
        }
        roundtrip(mainloop, core)?;
        match (move_playing, moved.len()) {
            (_, 0) => {}
            (true, n) => log::info!("sound: moved {n} playing app(s) to the cast"),
            (false, n) => log::info!("sound: kept {n} playing app(s) on their output"),
        }
        Ok(Some(Self {
            metadata,
            saved,
            moved,
            streams,
            links,
            output,
            _listeners: listeners,
            _registry: (registry, registry_listener),
        }))
    }

    /// Puts back the output the user had chosen before the cast, and the
    /// output of each app it moved that still plays, then waits (up to
    /// [`LEAVE_WAIT`]) for every app to leave the cast's output. Browsers
    /// whose output disappears under them reset their stream and stay
    /// silent, so the output must outlive the move.
    pub fn restore(self, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
        if let Some(meta) = self.metadata.borrow().as_ref() {
            // The default first, so apps let go of their target follow it.
            let (type_, value) = &self.saved;
            meta.set_property(0, KEY, type_.as_deref(), value.as_deref());
            let alive = self.streams.borrow();
            for (id, (type_, value)) in self.moved.iter().filter(|(id, _)| alive.contains(id)) {
                meta.set_property(*id, TARGET, type_.as_deref(), value.as_deref());
            }
        }
        // Best effort: without the roundtrip the change may never leave.
        if let Err(e) = roundtrip(mainloop, core) {
            log::warn!("sound: could not restore the default output: {e}");
            return;
        }
        let Some(output) = self.output.get() else {
            return;
        };
        let started = Instant::now();
        let feeding = || self.links.borrow().values().any(|&(_, n)| n == output);
        while feeding() && started.elapsed() < LEAVE_WAIT {
            run_for(mainloop, LEAVE_POLL);
        }
        if feeding() {
            log::warn!("sound: some apps still play to the cast's output as it closes");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_for_is_the_json_the_session_manager_writes() {
        assert_eq!(value_for("kastio-cast"), "{ \"name\": \"kastio-cast\" }");
    }

    #[test]
    fn names_recognises_a_left_over_claim() {
        assert!(names(&value_for("kastio-cast"), "kastio-cast"));
    }

    fn configured() -> String {
        let out = std::process::Command::new("pw-metadata")
            .args(["0", KEY])
            .output()
            .expect("pw-metadata");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Needs a running PipeWire session manager and `pw-metadata`. The node
    /// named does not exist, so no sound moves while it runs.
    #[test]
    #[ignore = "changes the live PipeWire default for a moment"]
    fn claim_then_restore_puts_the_users_choice_back() {
        const NODE: &str = "kastio-test-absent";
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).expect("loop");
        let context = pw::context::ContextRc::new(&mainloop, None).expect("context");
        let core = context.connect_rc(None).expect("core");
        let before = configured();
        let claimed = DefaultSink::claim(&mainloop, &core, NODE, false)
            .expect("claim")
            .expect("default metadata");
        let during = configured();
        claimed.restore(&mainloop, &core);
        let after = configured();
        assert!(during.contains(NODE), "during: {during}");
        assert_eq!(before, after);
    }

    #[test]
    fn names_ignores_other_outputs() {
        assert!(!names(
            "{ \"name\": \"alsa_output.kastio-cast-ish\" }",
            "kastio-cast"
        ));
    }

    fn routing() -> (BTreeSet<u32>, BTreeMap<u32, Link>, BTreeMap<u32, String>) {
        let streams = BTreeSet::from([10, 11, 12]);
        // 10 plays to speakers, 11 is not linked yet, 12 plays to the cast.
        let links = BTreeMap::from([(100, (10, 1)), (101, (12, 2))]);
        let names = BTreeMap::from([(1, "speakers".to_owned()), (2, "kastio-cast".to_owned())]);
        (streams, links, names)
    }

    #[test]
    fn current_outputs_keeps_an_app_on_the_device_it_plays_to() {
        let (streams, links, names) = routing();
        let kept = current_outputs(&streams, &BTreeMap::new(), &links, &names, "kastio-cast");
        assert_eq!(kept, vec![(10, "speakers".to_owned())]);
    }

    #[test]
    fn current_outputs_leaves_an_app_routed_by_hand_alone() {
        let (streams, links, names) = routing();
        let targets = BTreeMap::from([(10, (None, Some("headset".to_owned())))]);
        let kept = current_outputs(&streams, &targets, &links, &names, "kastio-cast");
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn previous_target_keeps_an_app_routed_by_hand() {
        let headset = (None, Some("alsa_output.headset".to_owned()));
        assert_eq!(previous_target(Some(&headset), "kastio-cast"), headset);
    }

    #[test]
    fn previous_target_is_none_for_an_app_following_the_default() {
        assert_eq!(previous_target(None, "kastio-cast"), (None, None));
    }

    #[test]
    fn previous_target_clears_a_left_over_move_to_the_cast() {
        let left_over = (None, Some("kastio-cast".to_owned()));
        assert_eq!(
            previous_target(Some(&left_over), "kastio-cast"),
            (None, None)
        );
    }
}
