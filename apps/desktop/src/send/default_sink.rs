// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes the cast's output device the system default for as long as the cast
//! runs, and puts the user's choice back afterwards.
//!
//! The choice lives in PipeWire's "default" metadata under
//! `default.configured.audio.sink`, which is what desktop sound settings and
//! `wpctl set-default` write; the session manager then moves every stream that
//! follows the default. If the cast dies without restoring, the session
//! manager falls back to another output as soon as ours disappears.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pipewire as pw;
use pw::metadata::{Metadata, MetadataListener};
use pw::types::ObjectType;

/// The metadata key the user's chosen output is stored under.
const KEY: &str = "default.configured.audio.sink";
/// The value type the session manager writes.
const JSON: &str = "Spa:String:JSON";

/// What `KEY` held before the cast: its type and value, both unset when the
/// user never picked an output.
type Saved = (Option<String>, Option<String>);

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
    _listeners: Rc<RefCell<Vec<MetadataListener>>>,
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
    /// Makes the node named `node` the default output. `None` when the server
    /// has no "default" metadata (no session manager): the output then stays
    /// a choice the user makes by hand.
    pub fn claim(
        mainloop: &pw::main_loop::MainLoopRc,
        core: &pw::core::CoreRc,
        node: &str,
    ) -> Result<Option<Self>, String> {
        let registry = core.get_registry_rc().map_err(|e| e.to_string())?;
        let metadata: Rc<RefCell<Option<Metadata>>> = Rc::new(RefCell::new(None));
        let listeners: Rc<RefCell<Vec<MetadataListener>>> = Rc::new(RefCell::new(Vec::new()));
        let current: Rc<RefCell<Saved>> = Rc::new(RefCell::new((None, None)));

        let found = metadata.clone();
        let kept = listeners.clone();
        let seen = current.clone();
        let weak = registry.downgrade();
        let _registry_listener = registry
            .add_listener_local()
            .global(move |global| {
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
                let listener = bound
                    .add_listener_local()
                    .property(move |subject, key, type_, value| {
                        if subject == 0 && key == Some(KEY) {
                            *seen.borrow_mut() =
                                (type_.map(str::to_owned), value.map(str::to_owned));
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
        if let Some(meta) = metadata.borrow().as_ref() {
            meta.set_property(0, KEY, Some(JSON), Some(&value_for(node)));
        }
        roundtrip(mainloop, core)?;
        Ok(Some(Self {
            metadata,
            saved,
            _listeners: listeners,
        }))
    }

    /// Puts back the output the user had chosen before the cast.
    pub fn restore(self, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
        if let Some(meta) = self.metadata.borrow().as_ref() {
            let (type_, value) = &self.saved;
            meta.set_property(0, KEY, type_.as_deref(), value.as_deref());
        }
        // Best effort: without the roundtrip the change may never leave.
        if let Err(e) = roundtrip(mainloop, core) {
            eprintln!("sound: could not restore the default output: {e}");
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
        let claimed = DefaultSink::claim(&mainloop, &core, NODE)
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
}
