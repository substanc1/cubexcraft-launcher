// CubeXCraft Launcher - ядро (Rust/Tauri). Интерфейс - app/src (Svelte), общение через invoke-команды и события.
mod api;
mod crypto;
mod gamewindow;
mod horizon;
mod java;
mod launch;
mod lite;
mod logs;
mod paths;
mod ping;
mod route;
mod selfupdate;
mod store;
mod sync;
mod timing;

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use store::{SavedAccount, Store};
use tauri::{Emitter, Manager, State};

const MAX_QUICK_ACCOUNTS: usize = 3;

struct Session {
    login: String,
    token: String,
    user: api::User,
}

/// запросы, начатые ещё при старте ядра, пока WebView2 поднимает интерфейс (~0,5 с): проверка обновления,
/// сохранённая сессия и список серверов. Команды интерфейса забирают готовый результат вместо нового запроса.
#[derive(Default)]
struct Prefetch {
    update: Option<tauri::async_runtime::JoinHandle<Option<selfupdate::Release>>>,
    me: Option<(
        String,
        tauri::async_runtime::JoinHandle<Result<api::User, api::ApiError>>,
    )>,
    profiles: Option<(
        String,
        tauri::async_runtime::JoinHandle<Result<Vec<Value>, api::ApiError>>,
    )>,
}

struct AppState {
    prefetch: Mutex<Prefetch>,
    store: Store,
    settings: Mutex<Value>,
    session: Mutex<Option<Session>>,
    profiles: Mutex<Vec<Value>>,
    cancel: Arc<AtomicBool>,
    /// вход ждёт подтверждения в Telegram: секрет запроса -> логин; флаг - игрок нажал «Отмена»
    twofa: Mutex<Option<(String, String)>>,
    twofa_cancel: Arc<AtomicBool>,
    index: Arc<Mutex<sync::Index>>,
    game_kill: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    presence: Mutex<Presence>,
    presence_kick: tokio::sync::Notify,
}

/// статус для друзей: ui - online/away (интерфейс: открыт или игрок отошёл), playing - сборка, на которой идёт игра
#[derive(Default, Clone)]
struct Presence {
    ui: String,
    playing: Option<String>,
}

type R<T> = Result<T, String>;

fn user_json(u: &api::User) -> Value {
    json!({ "username": u.username, "uuid": u.uuid, "skin": u.skin, "cloak": u.cloak })
}

fn device() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

impl AppState {
    fn save_settings(&self) {
        let s = self.settings.lock().unwrap().clone();
        let _ = self.store.save_settings(&s);
    }

    fn quick_list(&self) -> Value {
        let accounts = self.store.load_accounts();
        let s = self.settings.lock().unwrap();
        let list: Vec<Value> = s
            .get("quickAccounts")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str())
            .filter_map(|l| {
                accounts
                    .accounts
                    .iter()
                    .find(|a| a.login.eq_ignore_ascii_case(l))
            })
            .map(|a| json!({ "login": a.login, "username": a.username }))
            .collect();
        Value::Array(list)
    }

    fn remember(&self, login: &str, token: &str, user: &api::User) {
        let mut acc = self.store.load_accounts();
        acc.accounts
            .retain(|a| !a.login.eq_ignore_ascii_case(login));
        acc.accounts.insert(
            0,
            SavedAccount {
                login: login.into(),
                username: user.username.clone(),
                uuid: user.uuid.clone(),
                token: token.into(),
            },
        );
        self.store.save_accounts(&acc);
        let mut s = self.settings.lock().unwrap();
        let mut q: Vec<String> = s
            .get("quickAccounts")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
        q.retain(|l| !l.eq_ignore_ascii_case(login));
        q.insert(0, login.to_string());
        q.truncate(MAX_QUICK_ACCOUNTS);
        s["quickAccounts"] = json!(q);
        drop(s);
        // в accounts.dat - только аккаунты из быстрого списка
        let keep: Vec<String> = q;
        let mut acc = self.store.load_accounts();
        acc.accounts
            .retain(|a| keep.iter().any(|l| l.eq_ignore_ascii_case(&a.login)));
        self.store.save_accounts(&acc);
    }

    fn forget(&self, login: &str) {
        let mut acc = self.store.load_accounts();
        acc.accounts
            .retain(|a| !a.login.eq_ignore_ascii_case(login));
        self.store.save_accounts(&acc);
        let mut s = self.settings.lock().unwrap();
        let q: Vec<String> = s
            .get("quickAccounts")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .filter(|l| !l.eq_ignore_ascii_case(login))
            .collect();
        s["quickAccounts"] = json!(q);
    }

    fn token(&self) -> R<String> {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.token.clone())
            .ok_or_else(|| "auth.invalidtoken".to_string())
    }
}

// ---------------------------------------------------------------- старт

#[tauri::command]
async fn app_init(state: State<'_, AppState>) -> R<Value> {
    if !state.store.has_settings() {
        state.save_settings();
    }
    let accounts = state.store.load_accounts();
    let mut s = state.settings.lock().unwrap().clone();
    let has_saved = s
        .get("login")
        .and_then(|v| v.as_str())
        .map(|l| {
            accounts
                .accounts
                .iter()
                .any(|a| a.login.eq_ignore_ascii_case(l))
        })
        .unwrap_or(false);
    s["hasSavedSession"] = json!(has_saved);
    Ok(json!({
        "settings": s,
        "quickAccounts": state.quick_list(),
        "version": env!("CARGO_PKG_VERSION"),
        "javaVersion": "21",
        "platform": java::platform(),
        "updatesDir": store::updates_dir(&state.settings.lock().unwrap()).to_string_lossy(),
    }))
}

/// лёгкий режим из файла ПК-профиля CubeXCraft: если файл расходится с настройкой - берём файл («побеждает последнее»)
fn lite_pull(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let updates = store::updates_dir(&state.settings.lock().unwrap());
    let dir = lite::pc_dir(&updates);
    if !dir.exists() {
        return;
    }
    let Some(v) = lite::read(&dir) else { return };
    let changed = {
        let mut s = state.settings.lock().unwrap();
        if s["reduceEffects"].as_bool().unwrap_or(false) == v {
            false
        } else {
            if let Some(o) = s.as_object_mut() {
                o.insert("reduceEffects".into(), json!(v));
            }
            true
        }
    };
    if changed {
        state.save_settings();
        let _ = app.emit("settings-changed", json!({ "reduceEffects": v }));
    }
}

#[tauri::command]
fn settings_save(state: State<'_, AppState>, settings: Value) -> R<()> {
    let old_lite = state.settings.lock().unwrap()["reduceEffects"].as_bool().unwrap_or(false);
    let mut s = store::with_defaults(settings);
    if let Some(o) = s.as_object_mut() {
        o.remove("hasSavedSession");
    }
    let new_lite = s["reduceEffects"].as_bool().unwrap_or(false);
    *state.settings.lock().unwrap() = s;
    state.save_settings();
    if new_lite != old_lite {
        let dir = lite::pc_dir(&store::updates_dir(&state.settings.lock().unwrap()));
        if dir.exists() {
            let _ = lite::write(&dir, new_lite);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- вход

/// вход по паролю: { username, uuid, ... } или { twofa: { challenge, expiresIn, bot } } - тогда интерфейс
/// показывает ожидание и зовёт auth_2fa_wait
#[tauri::command]
async fn auth_login(state: State<'_, AppState>, login: String, password: String) -> R<Value> {
    match api::login(&route::http(), &login, &password, &device(), "poll")
        .await
        .map_err(String::from)?
    {
        api::LoginOutcome::Done(token, user) => {
            let out = user_json(&user);
            *state.session.lock().unwrap() = Some(Session { login, token, user });
            Ok(out)
        }
        api::LoginOutcome::TwoFa(tf) => {
            *state.twofa.lock().unwrap() = Some((tf.challenge.clone(), login));
            Ok(
                json!({ "twofa": { "challenge": tf.challenge, "expiresIn": tf.expires_in, "bot": tf.bot } }),
            )
        }
    }
}

/// ждать «✅ Это я» в Telegram-боте; ошибка "2fa.cancelled" - игрок сам нажал «Отмена»
#[tauri::command]
async fn auth_2fa_wait(state: State<'_, AppState>, challenge: String) -> R<Value> {
    let login = match state.twofa.lock().unwrap().as_ref() {
        Some((c, l)) if *c == challenge => l.clone(),
        _ => return Err("2fa.cancelled".into()),
    };
    state.twofa_cancel.store(false, Ordering::SeqCst);
    let mut net_errors = 0;
    loop {
        if state.twofa_cancel.load(Ordering::SeqCst) {
            return Err("2fa.cancelled".into());
        }
        match api::twofa_poll(&route::http(), &challenge).await {
            Ok(api::TwoFaPoll::Pending) => {
                net_errors = 0;
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            Ok(api::TwoFaPoll::Done(token, user)) => {
                *state.twofa.lock().unwrap() = None;
                let out = user_json(&user);
                *state.session.lock().unwrap() = Some(Session { login, token, user });
                return Ok(out);
            }
            Err(e) => {
                if state.twofa_cancel.load(Ordering::SeqCst) {
                    return Err("2fa.cancelled".into());
                }
                // обрыв сети - пробуем ещё, ответ сервера (отклонён / истёк) - сразу игроку
                if e.0.starts_with("Нет соединения") && net_errors < 5 {
                    net_errors += 1;
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                *state.twofa.lock().unwrap() = None;
                return Err(e.0);
            }
        }
    }
}

#[tauri::command]
async fn auth_2fa_cancel(state: State<'_, AppState>, challenge: String) -> R<()> {
    state.twofa_cancel.store(true, Ordering::SeqCst);
    *state.twofa.lock().unwrap() = None;
    api::twofa_cancel(&route::http(), &challenge).await;
    Ok(())
}

#[tauri::command]
async fn auth_restore(state: State<'_, AppState>, login: String) -> R<Value> {
    timing::mark("вход: запрос от интерфейса");
    let acc = state.store.load_accounts();
    let a = acc
        .accounts
        .iter()
        .find(|a| a.login.eq_ignore_ascii_case(&login))
        .cloned()
        .ok_or("auth.invalidtoken")?;
    let pre = match state.prefetch.lock().unwrap().me.take() {
        Some((l, h)) if l.eq_ignore_ascii_case(&a.login) => Some(h),
        _ => None,
    };
    let me = match pre {
        Some(h) => match h.await {
            Ok(r) => r,
            Err(_) => api::me(&route::http(), &a.token).await,
        },
        None => api::me(&route::http(), &a.token).await,
    };
    timing::mark("вход: сессия проверена");
    match me {
        Ok(user) => {
            let out = user_json(&user);
            *state.session.lock().unwrap() = Some(Session {
                login: a.login,
                token: a.token,
                user,
            });
            Ok(out)
        }
        Err(e) => {
            if e.0 == "auth.invalidtoken" {
                state.forget(&a.login);
                state.save_settings();
            }
            Err(e.0)
        }
    }
}

/// после входа: «сохранить пароль» = сохранить токен этой сессии (и в быстрый список аккаунтов)
#[tauri::command]
fn auth_remember(state: State<'_, AppState>, remember: bool) -> R<Value> {
    let sess = state
        .session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| (s.login.clone(), s.token.clone(), s.user.clone()));
    if let Some((login, token, user)) = sess {
        if remember {
            state.remember(&login, &token, &user);
        } else {
            state.forget(&login);
        }
        state.save_settings();
    }
    Ok(state.quick_list())
}

#[tauri::command]
async fn auth_logout(state: State<'_, AppState>) -> R<Value> {
    let sess = state.session.lock().unwrap().take();
    if let Some(s) = sess {
        let _ = api::social(
            &route::http(),
            &s.token,
            "presence/offline",
            Some(&json!({})),
        )
        .await;
        api::logout(&route::http(), &s.token).await;
        state.forget(&s.login);
        state.save_settings();
    }
    Ok(state.quick_list())
}

// ---------------------------------------------------------------- профили и серверы

#[tauri::command]
async fn profiles_list(state: State<'_, AppState>) -> R<Vec<Value>> {
    let token = state.token()?;
    let pre = match state.prefetch.lock().unwrap().profiles.take() {
        Some((t, h)) if t == token => Some(h),
        _ => None,
    };
    let fetched = match pre {
        Some(h) => match h.await {
            Ok(Ok(l)) => Ok(l),
            _ => api::profiles(&route::http(), &token).await,
        },
        None => api::profiles(&route::http(), &token).await,
    };
    let mut list = fetched.map_err(String::from)?;
    timing::mark("список серверов получен");
    list.sort_by(|a, b| {
        a["title"]
            .as_str()
            .unwrap_or("")
            .cmp(b["title"].as_str().unwrap_or(""))
    });
    *state.profiles.lock().unwrap() = list.clone();
    Ok(list)
}

#[tauri::command]
async fn server_ping(host: String, port: u16) -> R<ping::PingInfo> {
    ping::ping(&host, port).await
}

// ---------------------------------------------------------------- игра

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayOptions {
    #[serde(default)]
    ram: u64,
    #[serde(default)]
    full_screen: bool,
    #[serde(default)]
    auto_enter: bool,
}

/// Запуск игры по профилю: Horizon - своим путём; обычный клиент - маршрут, синхронизация файлов, запуск Java.
#[tauri::command]
async fn game_play(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    uuid: String,
    options: PlayOptions,
) -> R<()> {
    let token = state.token()?;
    let profile = state
        .profiles
        .lock()
        .unwrap()
        .iter()
        .find(|p| p["uuid"].as_str() == Some(uuid.as_str()))
        .cloned()
        .ok_or("Профиль не найден")?;
    state.cancel.store(false, Ordering::Relaxed);
    if horizon::is_horizon(&profile) {
        return play_horizon(&app, &state, &token, &profile, options).await;
    }
    route::ready().await; // маршрут (прямо или через ретранслятор РФ) выбран до скачивания
    let updates = store::updates_dir(&state.settings.lock().unwrap());
    let dir = profile["dir"].as_str().ok_or("dir")?.to_string();
    let asset_dir = profile["assetDir"].as_str().unwrap_or("assets").to_string();
    let emit = |stage: &'static str, p: sync::Progress| {
        let _ = app.emit("sync-progress", json!({ "stage": stage, "phase": p.phase, "done": p.done, "total": p.total,
            "filesDone": p.files_done, "filesTotal": p.files_total, "file": p.file, "speed": p.speed }));
    };

    timing::mark(&format!("ИГРАТЬ: {dir}"));
    // 1. всё сетевое разом: Java, три манифеста файлов и токен для игры (раньше - пять запросов по очереди)
    let app2 = app.clone();
    let java_progress = move |done, total| {
        let _ = app2.emit("sync-progress", json!({ "stage": "java", "phase": "download", "done": done, "total": total, "filesDone": 0, "filesTotal": 1, "file": "java", "speed": 0 }));
    };
    let http = route::http();
    let (java, m_libs, m_assets, m_client, gs) = tokio::join!(
        java::ensure(&http, &java_progress),
        api::manifest(&http, &token, "@cxl"),
        api::manifest(&http, &token, &asset_dir),
        api::manifest(&http, &token, &dir),
        api::game_session(&http, &token),
    );
    let java = java?;
    timing::mark("Java, манифесты и токен игры получены");

    // 2. файлы: свои библиотеки, assets, клиент
    let syncer = sync::Syncer {
        http: route::http(),
        cancel: state.cancel.clone(),
        index: state.index.clone(),
    };
    let index_path = paths::cxl_dir().join("index.json");
    let libs_dir = paths::cxl_dir().join("libs");
    let res: R<()> = async {
        let rules = sync::Rules {
            update_all: true,
            ..Default::default()
        };
        syncer
            .sync(&m_libs.map_err(String::from)?, &libs_dir, &rules, &|p| {
                emit("libs", p)
            })
            .await?;
        syncer
            .sync(
                &m_assets.map_err(String::from)?,
                &updates.join(&asset_dir),
                &rules,
                &|p| emit("assets", p),
            )
            .await?;
        let rules = sync::rules_from_profile(&profile);
        syncer
            .sync(
                &m_client.map_err(String::from)?,
                &updates.join(&dir),
                &rules,
                &|p| emit("client", p),
            )
            .await?;
        Ok(())
    }
    .await;
    state.index.lock().unwrap().save(&index_path);
    res?;
    timing::mark("файлы проверены");

    // 3. запуск
    let gs = gs.map_err(String::from)?;
    let client_dir = updates.join(&dir);
    let args = launch::build_args(&launch::LaunchParams {
        profile: &profile,
        client_dir: client_dir.clone(),
        assets_dir: updates.join(&asset_dir),
        cxl_libs: libs_dir,
        relay: route::relay(),
        ram_mb: options.ram,
        full_screen: options.full_screen,
        auto_enter: options.auto_enter,
        window: gamewindow::size(&app),
        username: gs.username.clone(),
        uuid: gs.uuid.clone(),
        access_token: gs.access_token.clone(),
    });
    launch::sync_fullscreen_option(&client_dir, options.full_screen);
    if dir == "CubeXCraft" {
        if lite::file(&client_dir).exists() && lite::read(&client_dir).is_some() {
            lite_pull(&app);
        } else {
            let v = state.settings.lock().unwrap()["reduceEffects"].as_bool().unwrap_or(false);
            let _ = lite::write(&client_dir, v);
        }
    }
    let _ = app.emit(
        "game-log",
        json!({ "line": format!("{} {}", java.display(), launch::redacted(&args)) }),
    );
    spawn_game(&app, &state, &java, &args, &client_dir, &[], false)?;
    // друзьям: «на сборке <название>» (до выхода из игры)
    let title = profile["title"].as_str().unwrap_or(&dir).to_string();
    state.presence.lock().unwrap().playing = Some(title);
    state.presence_kick.notify_one();
    Ok(())
}

/// профиль на движке Horizon (CubeXRust): без Java и библиотек - клиент под эту систему, данные игры и файл сессии
async fn play_horizon(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    token: &str,
    profile: &Value,
    options: PlayOptions,
) -> R<()> {
    let updates = store::updates_dir(&state.settings.lock().unwrap());
    // папка под эту машину - до любых запросов: нет пакета - ошибка сразу, кнопка «Играть» возвращается
    let dir = horizon::client_dir_name(profile)?;
    route::ready().await; // маршрут выбран до скачивания (как у Java-профилей)
    let data_dir = profile["assetDir"].as_str().ok_or("assetDir")?.to_string();
    let emit = |stage: &'static str, p: sync::Progress| {
        let _ = app.emit("sync-progress", json!({ "stage": stage, "phase": p.phase, "done": p.done, "total": p.total,
            "filesDone": p.files_done, "filesTotal": p.files_total, "file": p.file, "speed": p.speed }));
    };
    timing::mark(&format!("ИГРАТЬ (Horizon): {dir}"));
    let http = route::http();
    let (m_data, m_client, gs) = tokio::join!(
        api::manifest(&http, token, &data_dir),
        api::manifest(&http, token, &dir),
        api::game_session(&http, token),
    );
    let syncer = sync::Syncer {
        http: route::http(),
        cancel: state.cancel.clone(),
        index: state.index.clone(),
    };
    let index_path = paths::cxl_dir().join("index.json");
    let res: R<()> = async {
        let rules = sync::Rules {
            update_all: true,
            ..Default::default()
        };
        syncer
            .sync(
                &m_data.map_err(String::from)?,
                &updates.join(&data_dir),
                &rules,
                &|p| emit("assets", p),
            )
            .await?;
        let rules = sync::rules_from_profile(profile);
        syncer
            .sync(
                &m_client.map_err(String::from)?,
                &updates.join(&dir),
                &rules,
                &|p| emit("client", p),
            )
            .await?;
        Ok(())
    }
    .await;
    state.index.lock().unwrap().save(&index_path);
    res?;
    timing::mark("файлы проверены");

    let gs = gs.map_err(String::from)?;
    let client_dir = updates.join(&dir);
    let exe = horizon::exe(&client_dir);
    if !exe.is_file() {
        return Err(format!(
            "Клиент не найден: {} (пакет {dir} не скачан или повреждён)",
            exe.display()
        ));
    }
    horizon::prepare_exe(&exe);
    let session = horizon::write_session(&gs)?;
    let args = horizon::args(
        profile,
        &updates.join(&data_dir),
        &session,
        options.auto_enter,
    );
    let _ = app.emit(
        "game-log",
        json!({ "line": format!("{} {}", exe.display(), args.join(" ")) }),
    );
    let spawned = spawn_game(
        app,
        state,
        &exe,
        &args,
        &client_dir,
        &horizon::env(profile, &client_dir),
        true,
    );
    // клиент читает файл сессии при старте; дальше токен только в памяти игры
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        let _ = std::fs::remove_file(session);
    });
    spawned?;
    let title = profile["title"].as_str().unwrap_or(&dir).to_string();
    state.presence.lock().unwrap().playing = Some(title);
    state.presence_kick.notify_one();
    Ok(())
}

/// Запускает процесс Java-клиента и построчно читает его stdout/stderr.
fn spawn_game(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    java: &std::path::Path,
    args: &[String],
    cwd: &std::path::Path,
    env: &[(String, String)],
    horizon: bool,
) -> R<()> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut cmd = tokio::process::Command::new(java);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());
    if env.is_empty() {
        if let Some(home) = java.parent().and_then(|b| b.parent()) {
            cmd.env("JAVA_HOME", home);
        }
    }
    cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(target_os = "linux")]
    cmd.env("__GL_THREADED_OPTIMIZATIONS", "0");
    logs::prune_client(cwd);
    let started = std::time::SystemTime::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Не удалось запустить игру: {e}"))?;
    timing::mark(&format!("игра запущена (java {})", paths::game_arch()));
    let window_seen = child
        .id()
        .map(gamewindow::bring_to_front_when_shown)
        .unwrap_or_default();
    let win_arm64 = cfg!(windows) && paths::game_arch() == "arm64";
    let log_path = paths::cxl_dir().join("logs").join("game-latest.log");
    let _ = std::fs::create_dir_all(log_path.parent().unwrap());
    let log = Arc::new(Mutex::new(std::fs::File::create(&log_path).ok()));
    let menu_seen = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for out in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let app = app.clone();
        let log = log.clone();
        let menu_seen = menu_seen.clone();
        readers.push(tauri::async_runtime::spawn(async move {
            // байтами, а не lines(): одна строка не в UTF-8 (java.util.logging пишет в кодировке системы)
            // обрывала весь дальнейший журнал игры
            let mut reader = BufReader::new(out);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                // наш экран меню (мод cubexcraft-mainmenu) зарегистрирован - игра загрузилась
                if line.contains("CubexTitleScreen") && !menu_seen.swap(true, Ordering::Relaxed) {
                    timing::mark("главное меню игры");
                }
                if let Some(f) = log.lock().unwrap().as_mut() {
                    use std::io::Write;
                    let _ = writeln!(f, "{line}");
                }
                let _ = app.emit("game-log", json!({ "line": line }));
            }
        }));
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    *state.game_kill.lock().unwrap() = Some(tx);
    let _ = app.emit("game-started", json!({ "pid": child.id() }));
    let app2 = app.clone();
    let client_dir = cwd.to_path_buf();
    let is_cxc = client_dir.file_name().and_then(|n| n.to_str()) == Some("CubeXCraft");
    // пока игра запущена: опрос файла лёгкого режима раз в 5 с (останавливается выставлением stop после выхода)
    let stop = Arc::new(AtomicBool::new(false));
    if is_cxc {
        let app_poll = app.clone();
        let stop_poll = stop.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if stop_poll.load(Ordering::Relaxed) {
                    break;
                }
                lite_pull(&app_poll);
            }
        });
    }
    tauri::async_runtime::spawn(async move {
        let (code, killed) = tokio::select! {
            r = child.wait() => (r.ok().and_then(|s| s.code()).unwrap_or(-1), false),
            _ = rx => { let _ = child.kill().await; let _ = child.wait().await; (-1, true) }
        };
        stop.store(true, Ordering::Relaxed);
        if let Some(st) = app2.try_state::<AppState>() {
            *st.game_kill.lock().unwrap() = None;
            st.presence.lock().unwrap().playing = None;
            st.presence_kick.notify_one();
        }
        if is_cxc {
            lite_pull(&app2);
        }
        // Windows ARM: игра на ARM64-Java упала, не открыв окно - дальше x64-Java (в эмуляции, но работает)
        if win_arm64 && !killed && code != 0 && !window_seen.load(Ordering::Relaxed) {
            let _ = std::fs::write(paths::win_arm64_off_marker(), "");
            timing::mark("ARM64-Java: игра упала до окна - переключено на x64");
            let _ = app2.emit("game-log", json!({ "line": "[CubeXCraft] Игра на ARM64-Java не запустилась - следующий запуск будет на x64-Java" }));
        }
        // дочитать вывод игры до конца, затем при вылете сохранить журнал в cxl/logs/crashes
        for r in readers {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), r).await;
        }
        let saved = if !killed && code != 0 {
            logs::save_game_crash(code, &client_dir, started)
        } else {
            None
        };
        // Horizon: вылет меньше чем через 20 с после старта - пояснение в журнал и в поле message (game-exit)
        let early = horizon
            && !killed
            && code != 0
            && started
                .elapsed()
                .map(|d| d < std::time::Duration::from_secs(20))
                .unwrap_or(false);
        let message = if early {
            let journal = saved
                .clone()
                .unwrap_or_else(|| log_path.to_string_lossy().to_string());
            let text = format!("CubeXRust завершился с ошибкой (код {code}). Журнал: {journal}");
            let _ = app2.emit(
                "game-log",
                json!({ "line": format!("[CubeXCraft] {text}") }),
            );
            Some(text)
        } else {
            None
        };
        let _ = app2.emit(
            "game-exit",
            json!({ "code": code, "killed": killed, "saved": saved, "message": message }),
        );
    });
    Ok(())
}

#[tauri::command]
fn game_kill(state: State<'_, AppState>) {
    if let Some(tx) = state.game_kill.lock().unwrap().take() {
        let _ = tx.send(());
    }
}

#[tauri::command]
fn sync_cancel(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

// ---------------------------------------------------------------- папка сборки: сведения, удаление, проверка

fn is_running(state: &AppState) -> bool {
    state.game_kill.lock().unwrap().is_some()
}

fn find_profile(state: &AppState, uuid: &str) -> R<Value> {
    state
        .profiles
        .lock()
        .unwrap()
        .iter()
        .find(|p| p["uuid"].as_str() == Some(uuid))
        .cloned()
        .ok_or_else(|| "Профиль не найден".to_string())
}

/// symlink или junction (reparse point): по такой ссылке не заходим и её содержимое не трогаем
fn is_link(path: &std::path::Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    m.file_type().is_symlink() || is_reparse(&m)
}

#[cfg(windows)]
fn is_reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse(_m: &std::fs::Metadata) -> bool {
    false
}

/// папка сборки внутри updates. dir из профиля должен быть ровно одним компонентом пути и не служебной папкой.
/// Если папка уже есть, её настоящий путь (после canonicalize) обязан лежать внутри updates.
fn build_dir(updates: &std::path::Path, profile: &Value) -> R<std::path::PathBuf> {
    use std::path::{Component, Path};
    const BAD: &str = "Недопустимая папка сборки";
    let dir = profile["dir"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(BAD)?;
    if dir == "." || dir == ".." || dir.contains(['/', '\\', ':', '\0']) {
        return Err(BAD.into());
    }
    let mut comps = Path::new(dir).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err(BAD.into()),
    }
    if ["assets", "java", "libs"]
        .iter()
        .any(|r| r.eq_ignore_ascii_case(dir))
    {
        return Err(BAD.into());
    }
    if let Some(a) = profile["assetDir"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if a.eq_ignore_ascii_case(dir) {
            return Err(BAD.into());
        }
    }
    let path = updates.join(dir);
    if path.exists() {
        let root = updates.canonicalize().map_err(|_| BAD.to_string())?;
        let real = path.canonicalize().map_err(|_| BAD.to_string())?;
        if real == root || !real.starts_with(&root) {
            return Err(BAD.into());
        }
    }
    Ok(path)
}

/// (файлы, байты) папки рекурсивно; symlink/junction не раскрываются и не считаются
fn dir_usage(dir: &std::path::Path) -> (u64, u64) {
    if is_link(dir) {
        return (0, 0);
    }
    let (mut files, mut bytes) = (0u64, 0u64);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let p = e.path();
        if is_link(&p) {
            continue;
        }
        if p.is_dir() {
            let (f, b) = dir_usage(&p);
            files += f;
            bytes += b;
        } else if let Ok(m) = e.metadata() {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

/// путь относительно корня сборки, с '/'; у папки - с завершающим '/' (чтобы is_user_path смотрел на саму папку)
fn rel_in(root: &std::path::Path, p: &std::path::Path, is_dir: bool) -> String {
    let rel = p
        .strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if is_dir {
        format!("{rel}/")
    } else {
        rel
    }
}

/// удалить из папки сборки всё, кроме пользовательских путей, и пустые не-пользовательские подпапки; вернуть байты
fn remove_non_user(root: &std::path::Path, dir: &std::path::Path, freed: &mut u64) {
    if is_link(dir) {
        return; // корень-ссылка: содержимое чужое, не трогаем
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if is_link(&p) {
            // саму ссылку удаляем (не её цель), если она не пользовательский путь
            if !sync::is_user_path(&rel_in(root, &p, p.is_dir())) {
                if std::fs::remove_file(&p).is_err() {
                    let _ = std::fs::remove_dir(&p); // dir-symlink/junction на Windows
                }
            }
        } else if p.is_dir() {
            remove_non_user(root, &p, freed);
            if !sync::is_user_path(&rel_in(root, &p, true)) {
                let _ = std::fs::remove_dir(&p); // не удастся, если внутри остались пользовательские файлы
            }
        } else if !sync::is_user_path(&rel_in(root, &p, false)) {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&p).is_ok() {
                *freed += size;
            }
        }
    }
}

/// профиль для папки сборки: у horizon папка - из horizon.dirs под эту машину (ошибка, если пакета нет); у Java - dir как есть
fn build_profile(profile: &Value) -> R<Value> {
    let mut p = profile.clone();
    if horizon::is_horizon(profile) {
        p["dir"] = Value::String(horizon::client_dir_name(profile)?);
    }
    Ok(p)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildInfo {
    dir: String,
    path: String,
    bytes: u64,
    files: u64,
    exists: bool,
}

#[tauri::command]
async fn build_info(state: State<'_, AppState>, uuid: String) -> R<BuildInfo> {
    let profile = build_profile(&find_profile(&state, &uuid)?)?;
    let dir = profile["dir"].as_str().ok_or("dir")?.to_string();
    let path = build_dir(
        &store::updates_dir(&state.settings.lock().unwrap()),
        &profile,
    )?;
    let p2 = path.clone();
    let (exists, files, bytes) = tokio::task::spawn_blocking(move || {
        let exists = p2.is_dir() && !is_link(&p2);
        let (files, bytes) = if exists { dir_usage(&p2) } else { (0, 0) };
        (exists, files, bytes)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(BuildInfo {
        dir,
        path: path.to_string_lossy().to_string(),
        bytes,
        files,
        exists,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildDelete {
    removed_bytes: u64,
}

#[tauri::command]
async fn build_delete(state: State<'_, AppState>, uuid: String, keep_user: bool) -> R<BuildDelete> {
    if is_running(&state) {
        return Err("Сначала закройте игру".into());
    }
    let profile = build_profile(&find_profile(&state, &uuid)?)?;
    let path = build_dir(
        &store::updates_dir(&state.settings.lock().unwrap()),
        &profile,
    )?;
    let index = state.index.clone();
    let removed_bytes = tokio::task::spawn_blocking(move || -> R<u64> {
        let freed = if keep_user {
            let mut freed = 0u64;
            remove_non_user(&path, &path, &mut freed);
            freed
        } else {
            let (_, bytes) = dir_usage(&path);
            if path.exists() {
                std::fs::remove_dir_all(&path)
                    .map_err(|e| format!("Не удалось удалить папку: {e}"))?;
            }
            bytes
        };
        // записи кэша хэшей по удалённым файлам - из index; сохранённые файлы (миры и т.п.) остаются в кэше
        let folder = path.to_string_lossy().to_string();
        let mut idx = index.lock().unwrap();
        idx.files.retain(|k, _| {
            let inside = k.len() > folder.len()
                && k.starts_with(&folder)
                && matches!(k.as_bytes()[folder.len()], b'/' | b'\\');
            !(inside && !std::path::Path::new(k).exists())
        });
        idx.save(&paths::cxl_dir().join("index.json"));
        Ok(freed)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(BuildDelete { removed_bytes })
}

/// проверка сборки: библиотеки, assets и клиент сверяются с манифестами заново (sha1 каждого файла клиента),
/// лишние файлы клиента удаляются (deep_clean). Без Java и запуска игры.
#[tauri::command]
async fn build_verify(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    uuid: String,
) -> R<sync::SyncStats> {
    if is_running(&state) {
        return Err("Сначала закройте игру".into());
    }
    let token = state.token()?;
    let profile = build_profile(&find_profile(&state, &uuid)?)?;
    let is_hz = horizon::is_horizon(&profile); // у horizon библиотек Java нет: @cxl не сверяем
    let dir = profile["dir"].as_str().ok_or("dir")?.to_string();
    let asset_dir = profile["assetDir"].as_str().unwrap_or("assets").to_string();
    let updates = store::updates_dir(&state.settings.lock().unwrap());
    let client_dir = build_dir(&updates, &profile)?;
    state.cancel.store(false, Ordering::Relaxed);
    route::ready().await;
    let emit = |stage: &'static str, p: sync::Progress| {
        let _ = app.emit("sync-progress", json!({ "stage": stage, "phase": p.phase, "done": p.done, "total": p.total,
            "filesDone": p.files_done, "filesTotal": p.files_total, "file": p.file, "speed": p.speed }));
    };
    let http = route::http();
    let (m_libs, m_assets, m_client) = tokio::join!(
        async {
            if is_hz {
                None
            } else {
                Some(api::manifest(&http, &token, "@cxl").await)
            }
        },
        api::manifest(&http, &token, &asset_dir),
        api::manifest(&http, &token, &dir),
    );
    let syncer = sync::Syncer {
        http: route::http(),
        cancel: state.cancel.clone(),
        index: state.index.clone(),
    };
    let index_path = paths::cxl_dir().join("index.json");
    let libs_dir = paths::cxl_dir().join("libs");
    let res: R<sync::SyncStats> = async {
        let rules = sync::Rules {
            update_all: true,
            ..Default::default()
        };
        let a = match m_libs {
            Some(m) => {
                syncer
                    .sync(&m.map_err(String::from)?, &libs_dir, &rules, &|p| {
                        emit("libs", p)
                    })
                    .await?
            }
            None => sync::SyncStats::default(),
        };
        let b = syncer
            .sync(
                &m_assets.map_err(String::from)?,
                &updates.join(&asset_dir),
                &rules,
                &|p| emit("assets", p),
            )
            .await?;
        let rules = sync::Rules {
            force_hash: true,
            deep_clean: true,
            ..sync::rules_from_profile(&profile)
        };
        let c = syncer
            .sync(
                &m_client.map_err(String::from)?,
                &client_dir,
                &rules,
                &|p| emit("client", p),
            )
            .await?;
        Ok(sync::SyncStats {
            checked: a.checked + b.checked + c.checked,
            downloaded: a.downloaded + b.downloaded + c.downloaded,
            removed: a.removed + b.removed + c.removed,
        })
    }
    .await;
    state.index.lock().unwrap().save(&index_path);
    res
}

// ---------------------------------------------------------------- окно и система

/// отметка в журнале времени запуска от интерфейса (меню серверов показано и т.п.)
#[tauri::command]
fn timing_mark(what: String) {
    timing::mark(&what);
}

#[tauri::command]
fn window_show(window: tauri::WebviewWindow) {
    timing::mark("окно показано");
    let _ = window.show();
    let _ = window.set_focus();
}

#[tauri::command]
fn window_minimize(window: tauri::WebviewWindow) {
    let _ = window.minimize();
}

/// закрытие лаунчера убивает запущенную игру (PrimaryStage.close старого лаунчера)
#[tauri::command]
async fn window_close(app: tauri::AppHandle, state: State<'_, AppState>) -> R<()> {
    if let Some(tx) = state.game_kill.lock().unwrap().take() {
        let _ = tx.send(());
    }
    // друзьям сразу «не в сети» (иначе статус погаснет сам через 90 с)
    if let Ok(token) = state.token() {
        let empty = json!({});
        let http = route::http();
        let offline = api::social(&http, &token, "presence/offline", Some(&empty));
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1500), offline).await;
    }
    state.save_settings();
    state
        .index
        .lock()
        .unwrap()
        .save(&paths::cxl_dir().join("index.json"));
    std::thread::sleep(std::time::Duration::from_millis(150));
    app.exit(0);
    Ok(())
}

// ---------------------------------------------------------------- папка клиентов (настройки)

#[tauri::command]
async fn system_ram() -> R<Value> {
    Ok(json!({
        "total_mb": launch::total_ram_mb(),
        "auto_mb": launch::auto_ram_mb(),
    }))
}

#[tauri::command]
async fn updates_dir_pick(app: tauri::AppHandle) -> R<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Сменить директорию загрузок")
        .set_directory(paths::app_dir())
        .pick_folder(move |p| {
            let _ = tx.send(
                p.and_then(|p| p.into_path().ok())
                    .map(|p| p.to_string_lossy().to_string()),
            );
        });
    Ok(rx.await.unwrap_or(None))
}

/// DirBridge.move: перенести уже скачанные клиенты в новую папку (rename, иначе копирование + удаление)
#[tauri::command]
async fn updates_dir_change(state: State<'_, AppState>, path: String) -> R<String> {
    let from = store::updates_dir(&state.settings.lock().unwrap());
    let to = std::path::PathBuf::from(&path);
    if from != to && from.exists() {
        let (f2, t2) = (from.clone(), to.clone());
        tokio::task::spawn_blocking(move || move_dir(&f2, &t2))
            .await
            .map_err(|e| e.to_string())??;
    }
    state.settings.lock().unwrap()["updatesDir"] = json!(path);
    state.save_settings();
    Ok(path)
}

fn move_dir(from: &std::path::Path, to: &std::path::Path) -> R<()> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(from)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let dst = to.join(e.file_name());
        if std::fs::rename(e.path(), &dst).is_err() {
            copy_tree(&e.path(), &dst)?;
            let _ = if e.path().is_dir() {
                std::fs::remove_dir_all(e.path())
            } else {
                std::fs::remove_file(e.path())
            };
        }
    }
    let _ = std::fs::remove_dir(from);
    Ok(())
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> R<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
        for e in std::fs::read_dir(from)
            .map_err(|e| e.to_string())?
            .flatten()
        {
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
    } else {
        std::fs::copy(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
    }
    Ok(())
}

#[tauri::command]
fn open_path(path: String) -> R<()> {
    open::that_detached(path).map_err(|e| e.to_string())
}

/// папка журналов (cxl/logs; crash - сразу crashes)
#[tauri::command]
fn logs_open(crash: Option<bool>) -> R<()> {
    let mut dir = logs::dir();
    if crash.unwrap_or(false) && dir.join("crashes").is_dir() {
        dir = dir.join("crashes");
    }
    let _ = std::fs::create_dir_all(&dir);
    open::that_detached(dir).map_err(|e| e.to_string())
}

/// ошибка, показанная игроку в интерфейсе - в журнал ошибок этого запуска лаунчера
#[tauri::command]
fn log_error(msg: String) {
    logs::save_launcher_error(&msg);
}

// ---------------------------------------------------------------- новости сайта и голосование (правая колонка)

#[tauri::command]
async fn news_get(limit: Option<u32>, lang: Option<String>) -> R<Value> {
    api::news(&route::http(), limit, lang)
        .await
        .map_err(String::from)
}

// ---------------------------------------------------------------- друзья (launcher-friends.js на сайте)

#[tauri::command]
async fn friends_get(state: State<'_, AppState>) -> R<Value> {
    api::social(&route::http(), &state.token()?, "friends", None)
        .await
        .map_err(String::from)
}

/// request | accept | decline | remove | invite (server - сборка, куда зовём)
#[tauri::command]
async fn friends_action(
    state: State<'_, AppState>,
    action: String,
    username: String,
    server: Option<String>,
) -> R<Value> {
    if !["request", "accept", "decline", "remove", "invite"].contains(&action.as_str()) {
        return Err("bad action".into());
    }
    let body = json!({ "username": username, "server": server });
    api::social(
        &route::http(),
        &state.token()?,
        &format!("friends/{action}"),
        Some(&body),
    )
    .await
    .map_err(String::from)
}

/// read (прочитать все) | dismiss (убрать одно)
#[tauri::command]
async fn notes_action(state: State<'_, AppState>, action: String, id: Option<String>) -> R<Value> {
    if !["read", "dismiss"].contains(&action.as_str()) {
        return Err("bad action".into());
    }
    let body = json!({ "id": id });
    api::social(
        &route::http(),
        &state.token()?,
        &format!("notifications/{action}"),
        Some(&body),
    )
    .await
    .map_err(String::from)
}

/// интерфейс: online (лаунчер открыт) | away (свёрнут или без действий); сразу отправить
#[tauri::command]
fn presence_set(state: State<'_, AppState>, ui: String) {
    state.presence.lock().unwrap().ui = if ui == "away" {
        "away".into()
    } else {
        "online".into()
    };
    state.presence_kick.notify_one();
}

/// раз в 30 с (и сразу после presence_set/запуска/выхода из игры) - статус на сайт; в ответ снимок друзей,
/// заявок и уведомлений уходит в интерфейс событием friends-update
async fn presence_loop(app: tauri::AppHandle) {
    loop {
        let st = app.state::<AppState>();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            st.presence_kick.notified(),
        )
        .await;
        let Ok(token) = st.token() else { continue };
        let p = st.presence.lock().unwrap().clone();
        let body = match &p.playing {
            Some(server) => json!({ "state": "playing", "server": server }),
            None => json!({ "state": if p.ui == "away" { "away" } else { "online" } }),
        };
        if let Ok(v) = api::social(&route::http(), &token, "presence", Some(&body)).await {
            let _ = app.emit("friends-update", v);
        }
    }
}

// ---------------------------------------------------------------- самообновление

#[tauri::command]
async fn self_update_check(state: State<'_, AppState>) -> R<Option<selfupdate::Release>> {
    let pre = state.prefetch.lock().unwrap().update.take();
    let rel = match pre {
        Some(h) => h.await.ok().flatten(),
        None => selfupdate::check(&route::http()).await,
    };
    timing::mark(&format!(
        "проверка обновления: {}",
        rel.as_ref().map(|r| r.version.as_str()).unwrap_or("нет")
    ));
    Ok(rel)
}

#[tauri::command]
async fn self_update_apply(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    release: selfupdate::Release,
) -> R<()> {
    let app2 = app.clone();
    selfupdate::apply(&route::http(), &release, &move |done, total| {
        let _ = app2.emit(
            "selfupdate-progress",
            json!({ "done": done, "total": total }),
        );
    })
    .await?;
    state.save_settings();
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn open_url(url: String) -> R<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("bad url".into());
    }
    open::that_detached(route::site_url(&url)).map_err(|e| e.to_string())
}

/// пока поднимается интерфейс: проверка обновления (заодно прогревает DNS+TLS до сайта) и, если есть сохранённая
/// сессия, проверка этой сессии и список серверов - тем же токеном, параллельно. Не только при автовходе: игрок
/// с сохранённым входом почти всегда жмёт «ВОЙТИ», и к клику ответ уже готов (без этого вход шёл ~1 с)
fn start_prefetch(state: &AppState) {
    // каждый запрос сначала ждёт выбора маршрута (route::decide, обычно доли секунды): у кого режут прямой путь,
    // ответ больше 16 КБ (список серверов) иначе висел бы до таймаута 60 с
    let mut p = state.prefetch.lock().unwrap();
    p.update = Some(tauri::async_runtime::spawn(async move {
        route::ready().await;
        let r = selfupdate::check(&route::http()).await;
        timing::mark("предзагрузка: обновление проверено");
        r
    }));
    let s = state.settings.lock().unwrap().clone();
    let login = s.get("login").and_then(|v| v.as_str()).map(String::from);
    if let Some(login) = login {
        let acc = state.store.load_accounts();
        if let Some(a) = acc
            .accounts
            .iter()
            .find(|a| a.login.eq_ignore_ascii_case(&login))
        {
            let token = a.token.clone();
            p.me = Some((
                a.login.clone(),
                tauri::async_runtime::spawn(async move {
                    route::ready().await;
                    let r = api::me(&route::http(), &token).await;
                    timing::mark(&format!(
                        "предзагрузка: сессия {}",
                        if r.is_ok() { "ок" } else { "ошибка" }
                    ));
                    r
                }),
            ));
            let token = a.token.clone();
            p.profiles = Some((
                a.token.clone(),
                tauri::async_runtime::spawn(async move {
                    route::ready().await;
                    let r = api::profiles(&route::http(), &token).await;
                    timing::mark("предзагрузка: список серверов");
                    r
                }),
            ));
            timing::mark("предзагрузка: запросы отправлены");
        }
    }
}

pub fn run() {
    // до окна: дождаться выхода старого процесса (--wait-pid) и убрать *.old после самообновления
    selfupdate::on_startup();
    timing::init();
    route::init();
    let store = Store::open();
    let settings = store.load_settings();
    let index = sync::Index::load(&paths::cxl_dir().join("index.json"));
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .manage(AppState {
            prefetch: Mutex::new(Prefetch::default()),
            store,
            settings: Mutex::new(settings),
            session: Mutex::new(None),
            profiles: Mutex::new(Vec::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            twofa: Mutex::new(None),
            twofa_cancel: Arc::new(AtomicBool::new(false)),
            index: Arc::new(Mutex::new(index)),
            game_kill: Mutex::new(None),
            presence: Mutex::new(Presence::default()),
            presence_kick: tokio::sync::Notify::new(),
        })
        .setup(|app| {
            tauri::async_runtime::spawn(route::decide());
            start_prefetch(&app.state::<AppState>());
            let handle = app.handle().clone();
            lite_pull(&handle);
            tauri::async_runtime::spawn(presence_loop(handle));
            // страховка: если интерфейс не показал окно (ошибка JS и т.п.) - показать через 3 с
            if let Some(w) = app.get_webview_window("main") {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    if !w.is_visible().unwrap_or(true) {
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_init,
            settings_save,
            auth_login,
            auth_2fa_wait,
            auth_2fa_cancel,
            auth_restore,
            auth_remember,
            auth_logout,
            profiles_list,
            server_ping,
            game_play,
            game_kill,
            sync_cancel,
            build_info,
            build_delete,
            build_verify,
            timing_mark,
            window_show,
            window_minimize,
            window_close,
            open_url,
            friends_get,
            friends_action,
            notes_action,
            presence_set,
            news_get,
            system_ram,
            updates_dir_pick,
            updates_dir_change,
            open_path,
            logs_open,
            log_error,
            self_update_check,
            self_update_apply
        ])
        .run(tauri::generate_context!())
        .expect("error while running CubeXCraft launcher");
}

#[cfg(test)]
mod build_dir_tests {
    use super::build_dir;
    use serde_json::json;
    use std::path::PathBuf;

    fn tmp_updates() -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p =
            std::env::temp_dir().join(format!("cxl-build-dir-{}-{}", std::process::id(), nanos));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn rejects_unsafe_dir_names() {
        let up = tmp_updates();
        for d in [
            "", "   ", ".", "..", "../x", "a/b", "a\\b", "C:\\x", "C:x", "/abs", "assets",
            "Assets", "JAVA", "libs",
        ] {
            assert!(
                build_dir(&up, &json!({ "dir": d })).is_err(),
                "{d:?} должен быть отклонён"
            );
        }
        assert!(build_dir(&up, &json!({})).is_err());
        assert!(build_dir(&up, &json!({ "dir": "CubeXTech", "assetDir": "cubextech" })).is_err());
        let _ = std::fs::remove_dir_all(&up);
    }

    #[test]
    fn accepts_build_inside_updates() {
        let up = tmp_updates();
        let p = build_dir(&up, &json!({ "dir": "CubeXTech", "assetDir": "assets" })).unwrap();
        assert!(p.starts_with(&up));
        assert_ne!(p, up);
        assert_eq!(p.file_name().unwrap(), "CubeXTech");
        let _ = std::fs::remove_dir_all(&up);
    }
}
