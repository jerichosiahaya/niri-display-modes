use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, String>;
type Screens = Map<String, Value>;
const MODES: [(&str, &str); 4] = [
    ("internal", "PC screen only"),
    ("duplicate", "Duplicate"),
    ("extend", "Extend"),
    ("external", "Second screen only"),
];
static STOPPING: AtomicBool = AtomicBool::new(false);

struct Paths {
    config: PathBuf,
    runtime: PathBuf,
}

impl Paths {
    fn new() -> Result<Self> {
        let home = env::var_os("HOME").map(PathBuf::from);
        let config = match env::var_os("XDG_CONFIG_HOME") {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => home.ok_or("HOME is not set")?.join(".config"),
        };
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        Ok(Self {
            config: config.join("niri-display-modes/config.json"),
            runtime: runtime.join("niri-display-modes"),
        })
    }
    fn socket(&self) -> PathBuf {
        self.runtime.join("control.sock")
    }
}

fn label(mode: &str) -> Option<&'static str> {
    MODES
        .iter()
        .find(|(id, _)| *id == mode)
        .map(|(_, label)| *label)
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    // Drain both pipes while waiting so a large window list cannot deadlock.
    let mut stdout = child.stdout.take().ok_or("missing stdout")?;
    let mut stderr = child.stderr.take().ok_or("missing stderr")?;
    let out = thread::spawn(move || {
        let mut b = Vec::new();
        stdout.read_to_end(&mut b).map(|_| b)
    });
    let err = thread::spawn(move || {
        let mut b = Vec::new();
        stderr.read_to_end(&mut b).map(|_| b)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(1))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("{program} timed out"));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("{program}: {e}"));
            }
        }
    };
    let stdout = out
        .join()
        .map_err(|_| "stdout reader failed")?
        .map_err(|e| e.to_string())?;
    let stderr = err
        .join()
        .map_err(|_| "stderr reader failed")?
        .map_err(|e| e.to_string())?;
    let status = status?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr).trim().to_string();
        return Err(if detail.is_empty() {
            format!("{program} exited with {status}")
        } else {
            detail
        });
    }
    String::from_utf8(stdout).map_err(|e| e.to_string())
}

fn run_json(program: &str, args: &[&str]) -> Result<Value> {
    serde_json::from_str(&run(program, args)?)
        .map_err(|e| format!("{program} returned invalid JSON: {e}"))
}

fn outputs() -> Result<Screens> {
    run_json("niri", &["msg", "--json", "outputs"])?
        .as_object()
        .cloned()
        .ok_or_else(|| "Niri returned an invalid output list".into())
}

fn internal_output(screens: &Screens) -> Result<String> {
    let names: Vec<_> = screens
        .keys()
        .filter(|n| ["eDP-", "LVDS-", "DSI-"].iter().any(|p| n.starts_with(p)))
        .collect();
    if names.len() != 1 {
        return Err(format!(
            "Expected one built-in laptop display; found {}",
            names.len()
        ));
    }
    Ok(names[0].clone())
}

fn identity(name: &str, info: &Value) -> Value {
    json!({"connector": name, "make": info["make"], "model": info["model"], "serial": info["serial"]})
}

fn match_external(saved: &Value, screens: &Screens) -> Option<String> {
    let same_model =
        |info: &Value| info["make"] == saved["make"] && info["model"] == saved["model"];
    if saved["serial"].as_str().is_some_and(|s| !s.is_empty()) {
        let names: Vec<_> = screens
            .iter()
            .filter(|(_, info)| info["serial"] == saved["serial"] && same_model(info))
            .map(|(name, _)| name)
            .collect();
        return if names.len() == 1 {
            Some(names[0].clone())
        } else {
            None
        };
    }
    let name = saved["connector"].as_str()?;
    screens
        .get(name)
        .filter(|info| same_model(info))
        .map(|_| name.to_string())
}

fn is_active(screens: &Screens, name: &str) -> bool {
    screens
        .get(name)
        .and_then(|v| v.get("logical"))
        .is_some_and(|v| !v.is_null())
}

fn load_config(path: &Path) -> Result<Option<Value>> {
    let text = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read saved display preference: {e}")),
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("Cannot read saved display preference: {e}"))?;
    if !value.is_object()
        || value["mode"].as_str().and_then(label).is_none()
        || !value["external"].is_object()
    {
        return Err(format!(
            "Saved display preference is invalid; fix or remove {}",
            path.display()
        ));
    }
    Ok(Some(value))
}

fn save_config(path: &Path, data: &Value) -> Result<()> {
    let parent = path.parent().ok_or("Invalid config path")?;
    fs::create_dir_all(parent).map_err(|e| format!("Could not save display preference: {e}"))?;
    let tmp = path.with_extension("tmp");
    let mut text = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    text.push('\n');
    fs::write(&tmp, text)
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| format!("Could not save display preference: {e}"))
}

fn notify(message: &str, error: bool) {
    if let Ok(mut child) = Command::new("notify-send")
        .args([
            "-a",
            "Display modes",
            "-u",
            if error { "critical" } else { "normal" },
            "Display modes",
            message,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

struct Controller {
    paths: Paths,
    config: Option<Value>,
    mirror: Option<Child>,
    mode: Option<String>,
    error: Option<String>,
    topology: Option<Vec<(String, String, String, String)>>,
}

impl Controller {
    fn new(paths: Paths) -> Result<Self> {
        let config = load_config(&paths.config)?;
        Ok(Self {
            paths,
            config,
            mirror: None,
            mode: None,
            error: None,
            topology: None,
        })
    }
    fn output(name: &str, action: &str, extra: &[&str]) -> Result<()> {
        let mut args = vec!["msg", "output", name, action];
        args.extend_from_slice(extra);
        run("niri", &args).map(|_| ())
    }
    fn enable(name: &str) -> Result<()> {
        Self::output(name, "on", &[])?;
        for _ in 0..20 {
            if is_active(&outputs()?, name) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!("{name} did not turn on; no display was turned off"))
    }
    fn stop_mirror(&mut self) {
        if let Some(mut mirror) = self.mirror.take() {
            if matches!(mirror.try_wait(), Ok(None)) {
                // Only signal the child we created; never affect unrelated mirrors.
                unsafe {
                    libc::kill(mirror.id() as i32, libc::SIGTERM);
                }
                let start = Instant::now();
                while matches!(mirror.try_wait(), Ok(None))
                    && start.elapsed() < Duration::from_secs(2)
                {
                    thread::sleep(Duration::from_millis(10));
                }
                if matches!(mirror.try_wait(), Ok(None)) {
                    let _ = mirror.kill();
                }
            }
            let _ = mirror.wait();
        }
    }
    fn start_mirror(&mut self, source: &str, target: &str) -> Result<()> {
        let parent = unsafe { libc::getpid() };
        let mut cmd = Command::new("wl-mirror");
        cmd.args([
            "--fullscreen-output",
            target,
            "--title",
            "niri-display-modes-mirror",
            source,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0
                    || libc::getppid() != parent
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        self.mirror = Some(
            cmd.spawn()
                .map_err(|e| format!("Could not start wl-mirror: {e}"))?,
        );
        let result = (|| {
            for _ in 0..50 {
                let mirror = self.mirror.as_mut().ok_or("Mirror is unavailable")?;
                if mirror.try_wait().map_err(|e| e.to_string())?.is_some() {
                    return Err("wl-mirror exited before the mirror was ready".into());
                }
                let pid = mirror.id();
                let windows = run_json("niri", &["msg", "--json", "windows"])?;
                let workspaces = run_json("niri", &["msg", "--json", "workspaces"])?;
                let ids: Vec<_> = workspaces
                    .as_array()
                    .ok_or("Invalid workspace list")?
                    .iter()
                    .filter(|w| w["output"].as_str() == Some(target))
                    .map(|w| &w["id"])
                    .collect();
                if windows
                    .as_array()
                    .ok_or("Invalid window list")?
                    .iter()
                    .any(|w| {
                        w["pid"].as_u64() == Some(pid as u64) && ids.contains(&&w["workspace_id"])
                    })
                {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(format!("Mirror window did not appear on {target}"))
        })();
        if result.is_err() {
            self.stop_mirror();
        }
        result
    }
    fn select(&mut self, mode: &str, target: &str, remember: bool) -> Result<()> {
        let mode_label = label(mode).ok_or("Invalid display mode")?;
        let screens = outputs()?;
        let internal = internal_output(&screens)?;
        if target == internal || !screens.contains_key(target) {
            return Err("Select a connected external display".into());
        }
        let mut layout = self
            .config
            .as_ref()
            .and_then(|v| v["layout"].as_object())
            .cloned()
            .unwrap_or_default();
        for name in [&internal, target] {
            let logical = &screens[name]["logical"];
            if let (Some(x), Some(y)) = (logical["x"].as_i64(), logical["y"].as_i64()) {
                layout.insert(name.to_string(), json!({"x": x, "y": y}));
            }
        }
        Self::enable(if mode == "external" {
            target
        } else {
            &internal
        })?;
        if mode == "duplicate" || mode == "extend" {
            Self::enable(target)?;
        }
        self.stop_mirror();
        self.mode = None;
        let mut auto_positioned = false;
        if mode == "extend" || mode == "duplicate" {
            for name in [&internal, target] {
                if let Some(pos) = layout.get(name) {
                    if let (Some(x), Some(y)) = (pos["x"].as_i64(), pos["y"].as_i64()) {
                        Self::output(name, "position", &["set", &x.to_string(), &y.to_string()])?;
                    }
                }
            }
            // An output that was previously disabled has no logical position.
            // Let Niri place it instead of leaving it stacked at (0, 0), which
            // makes Extend look like a single display until the user moves it.
            if mode == "extend" && !layout.contains_key(target) {
                Self::output(target, "position", &["auto"])?;
                auto_positioned = true;
            }
        }
        match mode {
            "duplicate" => self.start_mirror(&internal, target)?,
            "internal" => Self::output(target, "off", &[])?,
            "external" => Self::output(&internal, "off", &[])?,
            _ => (),
        }
        let fresh = outputs()?;
        if auto_positioned {
            if let (Some(x), Some(y)) = (
                fresh[target]["logical"]["x"].as_i64(),
                fresh[target]["logical"]["y"].as_i64(),
            ) {
                layout.insert(target.to_string(), json!({"x": x, "y": y}));
            }
        }
        if mode != "external" && !is_active(&fresh, &internal) {
            return Err("The laptop display is not active".into());
        }
        if mode != "internal" && !is_active(&fresh, target) {
            return Err("The external display is not active".into());
        }
        if mode == "internal" && is_active(&fresh, target) {
            return Err("The external display did not turn off".into());
        }
        if mode == "external" && is_active(&fresh, &internal) {
            return Err("The laptop display did not turn off".into());
        }
        let new_config =
            json!({"mode": mode, "external": identity(target, &screens[target]), "layout": layout});
        if remember {
            save_config(&self.paths.config, &new_config)?;
            self.config = Some(new_config);
        }
        self.mode = Some(mode.to_string());
        self.error = None;
        notify(
            &format!(
                "{mode_label}{}",
                if mode == "duplicate" {
                    " — screen sharing is active"
                } else {
                    ""
                }
            ),
            false,
        );
        Ok(())
    }
    fn status(&mut self) -> Result<Value> {
        let screens = outputs()?;
        let internal = internal_output(&screens)?;
        let external: Vec<_> = screens.iter().filter(|(name, _)| *name != &internal).map(|(name, info)|
            json!({"name": name, "make": info["make"], "model": info["model"], "active": is_active(&screens, name)})).collect();
        let selected = self
            .config
            .as_ref()
            .and_then(|c| match_external(&c["external"], &screens));
        let laptop_on = is_active(&screens, &internal);
        let target_on = selected.as_ref().is_some_and(|s| is_active(&screens, s));
        let mirror_alive = self
            .mirror
            .as_mut()
            .is_some_and(|m| matches!(m.try_wait(), Ok(None)));
        let mode = match self.mode.as_deref() {
            Some("internal") if !laptop_on || (selected.is_some() && target_on) => None,
            Some("external") if laptop_on || !target_on => None,
            Some("extend" | "duplicate") if !laptop_on || !target_on => None,
            Some("duplicate") if !mirror_alive => None,
            other => other,
        };
        Ok(
            json!({"internal": internal, "outputs": external, "mode": mode,
            "saved_mode": self.config.as_ref().and_then(|c| c["mode"].as_str()), "selected": selected, "error": self.error}),
        )
    }
    fn reconcile(&mut self) -> Result<()> {
        let screens = outputs()?;
        let internal = internal_output(&screens)?;
        let fingerprint: Vec<_> = screens
            .iter()
            .map(|(name, info)| {
                (
                    name.clone(),
                    info["make"].to_string(),
                    info["model"].to_string(),
                    info["serial"].to_string(),
                )
            })
            .collect();
        if self.topology.as_ref() == Some(&fingerprint) {
            if self
                .mirror
                .as_mut()
                .is_some_and(|m| matches!(m.try_wait(), Ok(Some(_))))
            {
                self.mirror = None;
                self.mode = None;
                self.error = Some("Mirror stopped unexpectedly; select Duplicate to retry".into());
                notify(self.error.as_deref().unwrap_or("Mirror stopped"), true);
            }
            return Ok(());
        }
        self.topology = Some(fingerprint);
        let Some(config) = self.config.as_ref() else {
            return Ok(());
        };
        let target = match_external(&config["external"], &screens);
        let mode = config["mode"]
            .as_str()
            .ok_or("Invalid saved mode")?
            .to_string();
        match target {
            Some(target) => self.select(&mode, &target, false),
            None => {
                self.stop_mirror();
                if !is_active(&screens, &internal) {
                    Self::enable(&internal)?;
                }
                self.mode = Some("internal".into());
                self.error = None;
                Ok(())
            }
        }
    }
    fn dispatch(&mut self, request: &Value) -> Result<Value> {
        match request["action"].as_str() {
            Some("status") => self.status(),
            Some("select") => {
                self.select(
                    request["mode"].as_str().unwrap_or(""),
                    request["target"].as_str().unwrap_or(""),
                    true,
                )?;
                self.status()
            }
            Some("recover") => {
                Self::enable(&internal_output(&outputs()?)?)?;
                self.stop_mirror();
                self.mode = None;
                self.error = None;
                self.status()
            }
            _ => Err("Unknown command".into()),
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop_mirror();
    }
}

extern "C" fn handle_stop(_: libc::c_int) {
    STOPPING.store(true, Ordering::SeqCst);
}

fn serve(paths: Paths) -> Result<()> {
    fs::create_dir_all(&paths.runtime).map_err(|e| e.to_string())?;
    fs::set_permissions(&paths.runtime, fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.runtime.join("lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("Another display controller is running".into());
    }
    let socket = paths.socket();
    let mut controller = Controller::new(paths)?;
    match fs::remove_file(&socket) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    let listener = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_stop as *const () as libc::sighandler_t,
        );
        libc::signal(libc::SIGINT, handle_stop as *const () as libc::sighandler_t);
    }
    while !STOPPING.load(Ordering::SeqCst) {
        if let Err(error) = controller.reconcile() {
            if controller.error.as_deref() != Some(&error) {
                notify(&error, true);
            }
            controller.error = Some(error);
            controller.mode = None;
        }
        let mut fd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut fd, 1, 2000) };
        if ready <= 0 {
            continue;
        }
        let Ok((mut stream, _)) = listener.accept() else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::new();
        let parsed = BufReader::new(&stream)
            .take(8192)
            .read_until(b'\n', &mut raw)
            .map_err(|e| e.to_string())
            .and_then(|_| serde_json::from_slice::<Value>(&raw).map_err(|e| e.to_string()));
        let result = parsed.and_then(|request| {
            if !request.is_object() {
                return Err("Invalid request".into());
            }
            controller.dispatch(&request)
        });
        let reply = match result {
            Ok(mut data) => {
                data["ok"] = json!(true);
                data
            }
            Err(e) => {
                controller.error = Some(e.clone());
                json!({"ok": false, "error": e})
            }
        };
        let _ = stream.write_all(reply.to_string().as_bytes());
    }
    drop(controller);
    drop(listener);
    let _ = fs::remove_file(socket);
    drop(lock);
    Ok(())
}

fn request(paths: &Paths, payload: Value) -> Value {
    let result = (|| -> Result<Value> {
        let mut stream = UnixStream::connect(paths.socket()).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .map_err(|e| e.to_string())?;
        stream
            .write_all(format!("{payload}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    })();
    result.unwrap_or_else(|e| json!({"ok": false, "unavailable": true, "error": format!("Display controller unavailable: {e}")}))
}

fn emergency_recover() -> Result<()> {
    Controller::enable(&internal_output(&outputs()?)?)
}

fn choose(prompt: &str, choices: &[String]) -> Result<Option<String>> {
    let mut child = Command::new("noctalia")
        .args(["dmenu", "--prompt", prompt])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not open menu: {e}"))?;
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(format!("{}\n", choices.join("\n")).as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let result = child.wait_with_output().map_err(|e| e.to_string())?;
    let answer = String::from_utf8_lossy(&result.stdout).trim().to_string();
    Ok(if result.status.success() && choices.contains(&answer) {
        Some(answer)
    } else {
        None
    })
}

fn menu(paths: &Paths) -> Result<()> {
    let state = request(paths, json!({"action": "status"}));
    if state["ok"] != true {
        return Err(state["error"]
            .as_str()
            .unwrap_or("Display controller unavailable")
            .into());
    }
    let screens = state["outputs"].as_array().ok_or("Invalid output list")?;
    if screens.is_empty() {
        notify("Connect an external display to choose a mode", false);
        return Ok(());
    }
    let names: Vec<String> = screens
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    let target = if names.len() == 1 {
        names[0].clone()
    } else {
        match choose("External display", &names)? {
            Some(name) => name,
            None => return Ok(()),
        }
    };
    let selected = if state["selected"].as_str() == Some(&target) {
        state["mode"].as_str()
    } else {
        None
    };
    let choices: BTreeMap<String, &str> = MODES
        .iter()
        .map(|(id, text)| {
            (
                format!("{}{}", if selected == Some(*id) { "✓ " } else { "" }, text),
                *id,
            )
        })
        .collect();
    // Preserve Windows-style mode order rather than sorting the menu labels.
    let ordered: Vec<_> = MODES
        .iter()
        .map(|(id, text)| format!("{}{}", if selected == Some(*id) { "✓ " } else { "" }, text))
        .collect();
    let Some(answer) = choose("Display mode", &ordered)? else {
        return Ok(());
    };
    let reply = request(
        paths,
        json!({"action": "select", "mode": choices[&answer], "target": target}),
    );
    if reply["ok"] != true {
        return Err(reply["error"]
            .as_str()
            .unwrap_or("Could not change display mode")
            .into());
    }
    Ok(())
}

fn main() {
    let result = (|| -> Result<i32> {
        let paths = Paths::new()?;
        let args: Vec<String> = env::args().skip(1).collect();
        match args.as_slice() {
            [command] if command == "serve" => {
                serve(paths)?;
                Ok(0)
            }
            [command] if command == "menu" => {
                if let Err(e) = menu(&paths) {
                    notify(&e, true);
                    return Err(e);
                }
                Ok(0)
            }
            [command] if command == "status" || command == "recover" => {
                let mut reply = request(&paths, json!({"action": command}));
                if command == "recover" {
                    if reply["unavailable"] == true {
                        reply = match emergency_recover() {
                            Ok(()) => json!({"ok": true}),
                            Err(e) => json!({"ok": false, "error": e}),
                        };
                    }
                    notify(
                        if reply["ok"] == true {
                            "Laptop display restored"
                        } else {
                            reply["error"].as_str().unwrap_or("Recovery failed")
                        },
                        reply["ok"] != true,
                    );
                }
                println!("{reply}");
                Ok(if reply["ok"] == true { 0 } else { 1 })
            }
            [command, mode, target] if command == "select" => {
                let reply = request(
                    &paths,
                    json!({"action": command, "mode": mode, "target": target}),
                );
                println!("{reply}");
                Ok(if reply["ok"] == true { 0 } else { 1 })
            }
            _ => {
                eprintln!("Usage: niri-display-modes serve | status | select MODE OUTPUT | recover | menu");
                Ok(2)
            }
        }
    })();
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn screen(make: &str, model: &str, serial: Option<&str>) -> Value {
        json!({"make": make, "model": model, "serial": serial, "logical": {"x": 0, "y": 0}})
    }
    #[test]
    fn serial_matches_across_ports_but_not_ambiguously() {
        let info = screen("Example", "Monitor", Some("123"));
        let saved = identity("HDMI-A-2", &info);
        let mut screens = Screens::new();
        screens.insert("DP-1".into(), info.clone());
        assert_eq!(match_external(&saved, &screens).as_deref(), Some("DP-1"));
        screens.insert("DP-2".into(), info);
        assert_eq!(match_external(&saved, &screens), None);
    }
    #[test]
    fn connector_only_match_rejects_changed_monitor() {
        let saved = identity("HDMI-A-2", &screen("Example", "Monitor", None));
        let mut screens = Screens::new();
        screens.insert("HDMI-A-2".into(), screen("Example", "Other", None));
        assert_eq!(match_external(&saved, &screens), None);
    }
    #[test]
    fn requires_exactly_one_laptop_screen() {
        let mut screens = Screens::new();
        assert!(internal_output(&screens).is_err());
        screens.insert("eDP-1".into(), screen("A", "B", None));
        assert_eq!(internal_output(&screens).unwrap(), "eDP-1");
        screens.insert("eDP-2".into(), screen("A", "B", None));
        assert!(internal_output(&screens).is_err());
    }
}
