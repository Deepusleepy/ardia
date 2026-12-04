use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ardia_engine::mock::MockCall;
use ardia_engine::{BrowserEngine, EngineError, EngineEvent, MockBrowserEngine, ServiceEvent};
use ardia_state::actions::Action;
use ardia_state::ids::IdGen;
use ardia_state::persistence::session::{LoadOptions, SessionData};
use ardia_state::settings::SettingsPatch;
use ardia_state::{BrowserState, BrowserStore};
use ardia_ui::plugins::model::{ConsentOwner, PluginHost};
use serde_json::{Value, json};

use crate::coordinator::{AppCoordinator, CoordinatorConfig};

const ASKS_CONTROL: &str = r#"{"manifest":2,"name":"ctl","title":"Control","version":"1.0.0","permissions":{"control":true}}"#;
const ASKS_NOTHING: &str =
    r#"{"manifest":2,"name":"notes","title":"Notes","version":"1.0.0","permissions":{}}"#;
const DEADLINE: &str = "The control server didn't start.";
const WINDOWS_STUB: &str = "the ardia command is not on Windows yet";

struct Launch {
    app: Arc<AppCoordinator>,
    engine: Arc<MockBrowserEngine>,
    generation: Arc<AtomicU64>,
    ready: Arc<AtomicBool>,
    data: PathBuf,
    _telemetry: Option<crate::telemetry::test_client::Started>,
}

impl Drop for Launch {
    fn drop(&mut self) {
        self.app.begin_shutdown();
    }
}

fn write_plugin(data: &Path, name: &str, manifest: &str) {
    let folder = data.join("config/plugins").join(name);
    std::fs::create_dir_all(&folder).expect("plugin folder");
    std::fs::write(folder.join("plugin.json"), manifest).expect("manifest");
}

fn launch(data: &Path, telemetry: bool, before_plugins: impl FnOnce(&AppCoordinator)) -> Launch {
    launch_with(data, telemetry, true, |_| {}, before_plugins)
}

fn launch_with(
    data: &Path,
    telemetry: bool,
    engine_started: bool,
    saved: impl FnOnce(&BrowserStore),
    before_plugins: impl FnOnce(&AppCoordinator),
) -> Launch {
    let telemetry = telemetry.then(|| crate::telemetry::test_client::start_isolated(true));
    let store = Arc::new(BrowserStore::in_memory(
        BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("ctlrec"),
    ));
    saved(&store);
    let engine = Arc::new(if engine_started {
        MockBrowserEngine::started()
    } else {
        MockBrowserEngine::new()
    });
    let generation = Arc::new(AtomicU64::new(1));
    let ready = Arc::new(AtomicBool::new(engine_started));
    let (counter, answering) = (generation.clone(), ready.clone());
    engine.set_service_handler("ac_cli_control", move |_, args| {
        if !answering.load(Ordering::SeqCst) {
            return Err(EngineError::NotStarted);
        }
        let generation = if args.get("on").and_then(Value::as_bool) == Some(true) {
            counter.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            counter.load(Ordering::SeqCst)
        };
        Ok(match args.get("on").and_then(Value::as_bool) {
            Some(true) => {
                json!({ "state": "starting", "connections": 0, "generation": generation })
            }
            _ => json!({ "state": "off", "connections": 0, "generation": generation }),
        })
    });
    let shared: Arc<dyn BrowserEngine> = engine.clone();
    let app = AppCoordinator::new(
        store,
        shared,
        CoordinatorConfig {
            data_dir: Some(data.to_path_buf()),
            scratch: true,
            ..CoordinatorConfig::default()
        },
    );
    app.set_waker(|| {});
    app.start();
    let run = Launch {
        app,
        engine,
        generation,
        ready,
        data: data.to_path_buf(),
        _telemetry: telemetry,
    };
    run.pump();
    before_plugins(&run.app);
    run.pump();
    run.app.start_plugins(&run.data, true);
    run.pump();
    run
}

impl Launch {
    fn pump(&self) {
        for _ in 0..24 {
            if self.app.pump().rounds == 0 && self.app.poll_parked() == 0 {
                break;
            }
        }
    }

    fn control_on(&self) -> bool {
        self.app.store().snapshot().settings.cli_control
    }

    fn inferred(&self) -> bool {
        self.app
            .store()
            .snapshot()
            .settings_meta
            .inferred
            .iter()
            .any(|k| k == "cliControl")
    }

    fn engine_says(&self, state: &str, reason: Option<&str>) {
        let generation = self.generation.load(Ordering::SeqCst);
        let mut payload = json!({ "state": state, "connections": 0, "generation": generation });
        if let Some(reason) = reason {
            payload["reason"] = json!(reason);
        }
        self.engine.emit(EngineEvent::Service(ServiceEvent {
            topic: "cliControl".to_owned(),
            profile: None,
            off_the_record: false,
            payload,
        }));
        self.pump();
    }

    fn approve(&self, name: &str) {
        let service = self.app.plugin_service().expect("plugins");
        assert!(service.request_consent(name, ConsentOwner::Settings));
        let request = PluginHost::consent(service.as_ref()).expect("a consent sheet");
        assert!(service.answer_consent(ConsentOwner::Settings, request.id, true));
        self.pump();
    }

    fn rescan(&self) {
        self.app.plugin_service().expect("plugins").rescan();
        self.pump();
    }

    fn start_engine(&self) {
        self.ready.store(true, Ordering::SeqCst);
        self.engine.run_with_args(&[]).expect("the mock starts");
        self.pump();
    }

    fn sent(&self) -> Vec<Value> {
        self.engine
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                MockCall::Service { name, args, .. } if name == "ac_cli_control" => Some(args),
                _ => None,
            })
            .collect()
    }

    fn engine_says_for(&self, state: &str, generation: u64, reason: Option<&str>) {
        let mut payload = json!({ "state": state, "connections": 0, "generation": generation });
        if let Some(reason) = reason {
            payload["reason"] = json!(reason);
        }
        self.engine.emit(EngineEvent::Service(ServiceEvent {
            topic: "cliControl".to_owned(),
            profile: None,
            off_the_record: false,
            payload,
        }));
    }

    fn self_stopped(&self) {
        person(&self.app, true);
        self.pump();
        self.engine_says("on", None);
        self.engine_says("off", Some(DEADLINE));
        assert!(self.app.control_stopped_itself());
    }

    fn counts(&self) -> serde_json::Map<String, Value> {
        ardia_telemetry::counts::take(crate::counted::current_period().as_ref())
    }
}

fn count(counts: &serde_json::Map<String, Value>, field: &str) -> u64 {
    counts.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn person(app: &AppCoordinator, on: bool) {
    app.dispatch_action(Action::UpdateSettings {
        patch: SettingsPatch::new().set("cliControl", on),
        from_sync: false,
    })
    .expect("settings");
}

fn app_off(app: &AppCoordinator) {
    app.dispatch_action(Action::InferSettings {
        patch: SettingsPatch::new().set("cliControl", false),
    })
    .expect("settings");
}

fn approved_session(data: &Path) {
    write_plugin(data, "ctl", ASKS_CONTROL);
    let first = launch(data, false, |_| {});
    first.approve("ctl");
    assert!(
        first.control_on(),
        "approving a plugin that asks for control turns it on"
    );
}

#[test]
fn the_engine_stopping_control_itself_is_not_the_persons_off_and_is_counted_by_cause() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), true, |_| {});
    person(&run.app, true);
    run.pump();
    run.engine_says("on", None);
    run.counts();
    run.engine_says("off", Some(DEADLINE));
    run.engine_says("off", Some(DEADLINE));
    assert!(!run.control_on(), "the setting follows the engine");
    assert!(run.inferred(), "the Off is the app's own");
    assert!(!run.app.user_turned_control_off());
    let counts = run.counts();
    let stops: Vec<(&String, &Value)> = counts
        .iter()
        .filter(|(k, v)| k.starts_with("cli_control_self_stop_") && v.as_u64() != Some(0))
        .collect();
    assert_eq!(
        stops,
        vec![(&"cli_control_self_stop_deadline".to_owned(), &json!(1))]
    );
    person(&run.app, true);
    run.pump();
    run.app.stop_program_control_now();
    run.pump();
    assert!(
        run.app.user_turned_control_off(),
        "the pill's Stop is the person's Off"
    );
    assert!(!run.inferred());
    assert_eq!(
        count(&run.counts(), "cli_control_self_stop_listen"),
        0,
        "Stop from the pill is never a self-stop"
    );
}

#[test]
fn an_engine_without_a_control_server_leaves_control_on() {
    for message in [WINDOWS_STUB, ardia_engine::engine_api::UNSUPPORTED_REPLY] {
        let _scope = crate::control_scope::ControlScope::isolated();
        let dir = tempfile::tempdir().expect("data");
        let run = launch(dir.path(), false, |_| {});
        let asked = Arc::new(AtomicU64::new(0));
        let counted = asked.clone();
        run.engine
            .set_service_handler("ac_cli_control", move |_, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Err(EngineError::Service {
                    service: "ac_cli_control".to_owned(),
                    message: message.to_owned(),
                })
            });
        person(&run.app, true);
        run.pump();
        assert!(
            asked.load(Ordering::SeqCst) > 0,
            "{message:?} was never asked for"
        );
        assert!(run.control_on(), "{message:?} turned control off");
        assert!(
            !run.app.control_stopped_itself(),
            "{message:?} read as a failed control server"
        );
    }
}

#[test]
#[cfg(unix)]
fn approving_a_control_plugin_after_a_self_stop_turns_control_on_as_the_persons_choice() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    write_plugin(dir.path(), "ctl", ASKS_CONTROL);
    let run = launch(dir.path(), true, |app| {
        person(app, true);
        app_off(app);
    });
    assert!(!run.control_on());
    assert!(!run.app.user_turned_control_off());
    run.counts();
    run.approve("ctl");
    assert!(run.control_on());
    assert!(
        !run.inferred(),
        "approving the plugin is the person's own On"
    );
    let counts = run.counts();
    assert_eq!(count(&counts, "cli_control_restore_tries_approval"), 1);
    assert_eq!(count(&counts, "cli_control_restored"), 0);
    run.engine_says("on", None);
    assert_eq!(
        count(&run.counts(), "cli_control_restored"),
        1,
        "the server coming back after the try is counted"
    );
}

#[test]
#[cfg(unix)]
fn approving_a_control_plugin_leaves_an_off_the_person_chose_alone() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    write_plugin(dir.path(), "ctl", ASKS_CONTROL);
    let run = launch(dir.path(), true, |app| person(app, false));
    assert!(run.app.user_turned_control_off());
    run.counts();
    run.approve("ctl");
    assert!(!run.control_on());
    assert_eq!(
        count(&run.counts(), "cli_control_restore_tries_approval"),
        0
    );
}

#[test]
#[cfg(unix)]
fn a_launch_after_a_self_stop_asks_for_control_again_once() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let run = launch(dir.path(), true, app_off);
    assert!(run.control_on(), "the relaunch asks the engine again");
    assert!(
        run.inferred(),
        "the app turned it back on, the person didn't"
    );
    let counts = run.counts();
    assert_eq!(
        [
            count(&counts, "cli_control_restore_tries_launch"),
            count(&counts, "cli_control_restore_tries_approval"),
            count(&counts, "cli_control_restored"),
        ],
        [1, 0, 0],
        "a try, and no claim yet that the engine came back"
    );
    run.engine_says("on", None);
    assert_eq!(count(&run.counts(), "cli_control_restored"), 1);
    run.engine_says("off", Some(DEADLINE));
    assert!(!run.control_on());
    assert!(run.inferred());
    run.rescan();
    assert!(
        !run.control_on(),
        "one retry per launch, so a failing start can't loop"
    );
}

#[test]
#[cfg(unix)]
fn a_launch_leaves_an_off_the_person_chose_alone() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let run = launch(dir.path(), true, |app| person(app, false));
    assert!(run.app.user_turned_control_off());
    assert!(!run.control_on());
    assert_eq!(count(&run.counts(), "cli_control_restore_tries_launch"), 0);
}

#[test]
#[cfg(unix)]
fn the_launch_retry_waits_until_a_plugin_that_asks_for_control_is_active() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let ctl = dir.path().join("config/plugins/ctl");
    let parked = dir.path().join("parked-ctl");
    std::fs::rename(&ctl, &parked).expect("park the plugin");
    write_plugin(dir.path(), "notes", ASKS_NOTHING);
    let run = launch(dir.path(), true, app_off);
    assert!(
        !run.control_on(),
        "nothing active asks for control on the first pass"
    );
    run.counts();
    let service = run.app.plugin_service().expect("plugins");
    ardia_telemetry::counts::counting_under(None, || service.rescan());
    std::fs::rename(&parked, &ctl).expect("bring the plugin back");
    run.rescan();
    assert!(
        run.control_on(),
        "control comes back once the plugin is active"
    );
    assert_eq!(count(&run.counts(), "cli_control_restore_tries_launch"), 1);
}

#[test]
fn an_app_write_keeps_the_persons_choice_apart() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), false, |_| {});
    let app = &run.app;
    app.set_control_by_app(true);
    app.set_control_by_app(false);
    assert!(app.control_stopped_itself());
    assert!(!app.user_turned_control_off());
    app.set_control_by_user(false);
    assert!(!app.control_stopped_itself());
    assert!(app.user_turned_control_off());
    app.set_control_by_user(true);
    app.set_control_by_app(false);
    assert!(
        !app.user_turned_control_off(),
        "an Off the app writes after the person's On is still the app's"
    );
}

const WRITERS: &[(&str, &str)] = &[
    ("ardia-state/src/settings.rs", "the setting's own spec"),
    (
        "ardia-app/src/program_control.rs",
        "set_control_by_user and set_control_by_app",
    ),
    (
        "ardia-app/src/plugins/service.rs",
        "approving a plugin that asks for control, the person's own choice",
    ),
    (
        "ardia-ui/src/settings/rows.rs",
        "the Settings switch, the person's own choice",
    ),
    (
        "ardia-app/src/config_settings.rs",
        "names cliControl only to refuse it from config.json",
    ),
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "tests" | "race_lab" | "target") {
                sources(&path, out);
            }
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && name != "regressions.rs"
            && name != "program_control_recovery.rs"
        {
            out.push(path);
        }
    }
}

#[test]
fn cli_control_is_written_only_through_a_setter_that_says_whose_choice_it_is() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates");
    let mut files = Vec::new();
    for krate in ["ardia-app", "ardia-ui", "ardia-state"] {
        sources(&crates.join(krate).join("src"), &mut files);
    }
    let mut strays: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(path).ok()?;
            let shipped = text.split("#[cfg(test)]").next().unwrap_or_default();
            let relative = path
                .strip_prefix(crates)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            (shipped.contains("\"cliControl\"")
                && !WRITERS.iter().any(|(file, _)| *file == relative))
            .then_some(relative)
        })
        .collect();
    strays.sort();
    assert!(
        strays.is_empty(),
        "write cliControl with set_control_by_user (Settings, the pill's Stop) or set_control_by_app (anything the app decides by itself): {strays:?}"
    );
}

#[test]
#[cfg(unix)]
fn a_launch_retry_before_the_engine_starts_waits_for_it_instead_of_failing() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let run = launch_with(dir.path(), true, false, |_| {}, app_off);
    assert!(
        run.control_on(),
        "the retry asks for control while the engine starts"
    );
    assert!(
        run.sent().is_empty(),
        "nothing is sent to an engine that hasn't started"
    );
    run.start_engine();
    assert!(
        run.control_on(),
        "the start isn't spent on an engine that wasn't ready"
    );
    assert_eq!(run.sent().last(), Some(&json!({ "on": true })));
    assert_eq!(count(&run.counts(), "cli_control_restore_tries_launch"), 1);
}

#[test]
fn an_older_off_with_a_reason_queued_behind_a_restore_doesnt_stop_it() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), true, |_| {});
    run.self_stopped();
    let older = run.generation.load(Ordering::SeqCst);
    run.app
        .restore_control_at_launch(ardia_telemetry::consent_now());
    run.engine_says_for("off", older, Some(DEADLINE));
    run.pump();
    assert!(run.control_on(), "the restore's own request decides");
    assert_eq!(run.sent().last(), Some(&json!({ "on": true })));
    run.engine_says("on", None);
    assert_eq!(count(&run.counts(), "cli_control_restored"), 1);
}

#[test]
fn off_then_on_before_the_next_pump_sends_both_and_ends_the_restore() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), true, |_| {});
    run.self_stopped();
    run.app
        .restore_control_at_launch(ardia_telemetry::consent_now());
    run.pump();
    let restore_generation = run.generation.load(Ordering::SeqCst);
    let before = run.sent().len();
    run.counts();
    person(&run.app, false);
    person(&run.app, true);
    run.pump();
    assert_eq!(
        run.sent()[before..],
        [json!({ "on": false }), json!({ "on": true })]
    );
    run.engine_says_for("on", restore_generation, None);
    run.pump();
    run.engine_says("on", None);
    assert_eq!(
        count(&run.counts(), "cli_control_restored"),
        0,
        "the person's own On isn't the superseded restore coming back"
    );
}

#[test]
fn a_reason_is_classified_exactly_as_the_engine_sent_it() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), true, |_| {});
    for reason in [" Couldn't listen on 127.0.0.1.", " "] {
        person(&run.app, true);
        run.pump();
        run.engine_says("on", None);
        run.counts();
        run.engine_says("off", Some(reason));
        assert!(
            !run.control_on(),
            "{reason:?} is a reason, so the engine stopped itself"
        );
        let counts = run.counts();
        assert_eq!(
            [
                count(&counts, "cli_control_self_stop_listen"),
                count(&counts, "cli_control_self_stop_other"),
            ],
            [0, 1],
            "{reason:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn a_background_rescan_never_overrides_an_off_the_person_writes_before_the_next_pump() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let ctl = dir.path().join("config/plugins/ctl");
    let parked = dir.path().join("parked-ctl");
    std::fs::rename(&ctl, &parked).expect("park the plugin");
    let run = launch(dir.path(), true, app_off);
    std::fs::rename(&parked, &ctl).expect("bring the plugin back");
    run.counts();
    let service = run.app.plugin_service().expect("plugins");
    std::thread::spawn(move || service.rescan())
        .join()
        .expect("the worker's rescan");
    assert!(
        !run.control_on(),
        "the retry decides on the main thread, not on the worker"
    );
    person(&run.app, false);
    run.pump();
    assert!(!run.control_on(), "the person's Off stands");
    assert!(run.app.user_turned_control_off());
    assert_eq!(count(&run.counts(), "cli_control_restore_tries_launch"), 0);
}

#[test]
#[cfg(unix)]
fn a_preboot_retry_from_a_saved_app_off_still_asks_the_engine_for_its_status_first() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    approved_session(dir.path());
    let saved_app_off = |store: &BrowserStore| {
        store
            .dispatch(Action::InferSettings {
                patch: SettingsPatch::new().set("cliControl", false),
            })
            .expect("the saved Off");
    };
    let run = launch_with(dir.path(), true, false, saved_app_off, |_| {});
    assert!(run.app.control_stopped_itself() || run.control_on());
    run.start_engine();
    assert!(run.control_on());
    assert_eq!(
        run.sent(),
        vec![json!({}), json!({ "on": true })],
        "the first call asks for the status of the saved Off, as main's first sync does"
    );
}

#[test]
fn a_request_takes_the_consent_of_its_write_even_when_another_thread_delivers_it() {
    let _scope = crate::control_scope::ControlScope::isolated();
    let dir = tempfile::tempdir().expect("data");
    let run = launch(dir.path(), true, |_| {});
    run.self_stopped();
    let before = ardia_telemetry::consent_now();
    let client = run._telemetry.as_ref().expect("telemetry").client.clone();
    ardia_telemetry::reset_anonymous_id(&client);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while ardia_telemetry::consent_now() == before {
        assert!(
            std::time::Instant::now() < deadline,
            "the new consent period"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let now = ardia_telemetry::consent_now();
    run.engine.set_service_handler("ac_cli_control", |_, args| {
        Ok(if args.get("on").and_then(Value::as_bool) == Some(true) {
            json!({ "state": "off", "connections": 0, "generation": 50, "reason": "Couldn't listen on 127.0.0.1." })
        } else {
            json!({ "state": "off", "connections": 0, "generation": 50 })
        })
    });
    let (holding_tx, holding) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    let go_rx = parking_lot::Mutex::new(Some(go_rx));
    let worker_thread = parking_lot::Mutex::new(None::<std::thread::ThreadId>);
    let worker_thread = Arc::new(worker_thread);
    let held_by = worker_thread.clone();
    let holding_tx = parking_lot::Mutex::new(Some(holding_tx));
    let _blocker = run.app.store().subscribe(
        ardia_state::Interest::Topics(ardia_state::Topics::ALL),
        move |_| {
            if *held_by.lock() != Some(std::thread::current().id()) {
                return;
            }
            let Some(go) = go_rx.lock().take() else {
                return;
            };
            if let Some(holding) = holding_tx.lock().take() {
                let _ = holding.send(());
            }
            let _ = go.recv();
        },
    );
    let store = run.app.store().clone();
    let stale = before;
    let worker = std::thread::spawn(move || {
        *worker_thread.lock() = Some(std::thread::current().id());
        ardia_telemetry::counts::counting_under(stale, || {
            store
                .dispatch(Action::UpdateSettings {
                    patch: SettingsPatch::new().set("appearance", "dark"),
                    from_sync: false,
                })
                .expect("the worker's write");
        });
    });
    holding
        .recv()
        .expect("the worker holds the store's delivery");
    ardia_telemetry::counts::counting_under(now.clone(), || {
        run.app.restore_control_at_launch(None);
    });
    go.send(()).expect("let the worker go");
    worker.join().expect("the worker");
    run.counts();
    run.pump();
    let counts = ardia_telemetry::counts::take(now.as_ref());
    assert_eq!(
        count(&counts, "cli_control_self_stop_listen"),
        1,
        "the failed start is counted in the period it was asked in"
    );
}
