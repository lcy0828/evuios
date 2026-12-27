//! Questions only the owner can answer. The text is EvuiOS's own, shown by EvuiOS's own pages; an app can
//! neither write it nor press the button. What an app may do in the car is decided on the car's screen.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evpkg_spec::automation::Automation;
use evpkg_spec::provide::laid_open;
use evpkg_spec::{Cap, Grant, Level, Manifest};
use evuios_api::{ApiError, ErrorCode};
use evuios_policy::confirm::{Admission, CONFIRM_TIMEOUT_S};
use evuios_policy::ConfirmGate;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::bus::To;
use crate::core::Core;
use crate::partners::{self, Right};
use crate::session::random_hex;
use crate::{automation, root};

const PERMISSION_TIMEOUT_S: u64 = 60;
/// Someone may have to walk over and read the label.
const TYPING_TIMEOUT_S: u64 = 180;
/// What an app is and what it asks for is worth reading.
const INSTALL_TIMEOUT_S: u64 = 600;

#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
    /// `primary`, `danger` or `plain`
    pub style: &'static str,
    /// Second line. Choices that have one are listed, not placed side by side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Shown with the icon of this app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Input {
    pub label: String,
    pub placeholder: &'static str,
    pub value: String,
}

/// The button that sends what was typed.
const TYPED: &str = "typed";
const MAX_TYPED: usize = 200;

#[derive(Clone, Debug, Serialize)]
pub struct Prompt {
    pub id: String,
    pub app_id: String,
    pub title: String,
    pub publisher: String,
    pub lines: Vec<String>,
    /// Something the app has written, word for word and marked as such: a command it wants to run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// What to look out for.
    pub caution: Option<String>,
    /// In smaller print: how the app explains itself, marked as its words, and what holds from then on.
    pub notes: Vec<String>,
    pub choices: Vec<Choice>,
    /// Something the owner may type. The answer is then the text, given with the choice [`TYPED`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Input>,
    /// It is about installing this, see `store::review`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<Value>,
    pub timeout_s: u64,
    /// Only this shell shows it; `None`: every EvuiOS page on the car's screen.
    pub page: Option<String>,
    /// Also shown and answered on a phone or computer far away, where the owner can do the same thing in
    /// EvuiOS's own pages.
    pub anywhere: bool,
}

#[derive(Default)]
pub struct Prompts {
    open: Mutex<BTreeMap<String, (Prompt, oneshot::Sender<String>)>>,
    gate: Mutex<ConfirmGate>,
    /// One question per app at a time; the next one sees the answer to the first.
    turns: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

fn choice(value: &str, label: &str, style: &'static str) -> Choice {
    Choice { value: value.into(), label: label.into(), style, note: None, app_id: None }
}

impl Prompts {
    pub fn open(&self) -> Vec<Prompt> {
        self.open.lock().unwrap().values().map(|(p, _)| p.clone()).collect()
    }

    pub fn answer(&self, id: &str, value: &str, text: Option<&str>) -> bool {
        let mut g = self.open.lock().unwrap();
        if !g.get(id).is_some_and(|(p, _)| p.choices.iter().any(|c| c.value == value)) {
            return false;
        }
        let typed = value == TYPED && g.get(id).is_some_and(|(p, _)| p.input.is_some());
        let answer = match text {
            _ if !typed => value,
            Some(t) if t.len() <= MAX_TYPED => t,
            _ => return false,
        };
        g.remove(id).is_some_and(|(_, tx)| tx.send(answer.into()).is_ok())
    }

    pub fn is_for_anywhere(&self, id: &str) -> bool {
        self.open.lock().unwrap().get(id).is_some_and(|(p, _)| p.anywhere)
    }

    /// Takes down what it still wants to know. There is nobody left to be allowed anything.
    pub fn forget_app(&self, app_id: &str) {
        self.open.lock().unwrap().retain(|_, (p, _)| p.app_id != app_id);
        self.turns.lock().unwrap().remove(app_id);
    }

    fn turn(&self, app_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.turns.lock().unwrap().entry(app_id.into()).or_default().clone()
    }
}

/// Where a question appears.
#[derive(Clone, Copy)]
pub enum At<'a> {
    /// Around the app's page that needs the answer.
    Session(&'a str),
    /// On this page of the car's screen: a desk, or an app on one.
    Page(&'a str),
    /// On every one of EvuiOS's pages in the car.
    Anywhere,
}

impl<'a> From<Option<&'a str>> for At<'a> {
    fn from(session: Option<&'a str>) -> Self {
        session.map_or(At::Anywhere, At::Session)
    }
}

/// Removes the question from all screens and lets the app ask again, also when the caller gave up waiting.
struct Shown<'a> {
    core: &'a Core,
    id: String,
    app_id: String,
    agreed: Option<bool>,
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        let core = self.core;
        core.prompts.open.lock().unwrap().remove(&self.id);
        core.bus.send(To::System, "prompt.closed", json!({"id": self.id}));
        let mut gate = core.prompts.gate.lock().unwrap();
        match self.agreed {
            Some(yes) => gate.finish(&self.app_id, yes, core.now()),
            None => gate.abandon(&self.app_id),
        }
    }
}

/// `Ok("cancel")` when the owner said no or did nothing.
async fn ask<'a>(core: &Core, at: impl Into<At<'a>>, mut p: Prompt) -> Result<String, ApiError> {
    p.page = match at.into() {
        // Music may go on behind another app, but nothing behind it may put a question on top of it.
        At::Session(s) if !core.sessions.in_use_or_wait(s).await => return Err(ErrorCode::NoDisplay.into()),
        At::Session(s) if p.anywhere => core.sessions.shell_of(s),
        At::Session(s) => core.sessions.display_of(s),
        At::Page(p) if !core.sessions.on_screen(p) => return Err(ErrorCode::NoDisplay.into()),
        At::Page(p) => Some(p.to_owned()),
        At::Anywhere => None,
    };
    // A page on a phone may ask, but what matters in the car only the car's own screen can answer.
    if p.page.is_none() && !core.sessions.has_display() {
        return Err(ErrorCode::NoDisplay.into());
    }
    match core.prompts.gate.lock().unwrap().admit(&p.app_id, core.now()) {
        Admission::Ask => {}
        Admission::AlreadyAsking => return Err(ErrorCode::RateLimited.into()),
        Admission::PausedFor(s) => {
            let m = format!("刚刚连续取消了多次，{} 分钟后才能再次请求", s.div_ceil(60));
            return Err(ApiError::new(ErrorCode::RateLimited, m));
        }
    }
    let (tx, rx) = oneshot::channel();
    let mut shown = Shown { core, id: p.id.clone(), app_id: p.app_id.clone(), agreed: None };
    core.prompts.open.lock().unwrap().insert(p.id.clone(), (p.clone(), tx));
    core.bus.send(To::System, "prompt", json!(p));
    let gone = async {
        match &p.page {
            Some(page) => core.sessions.until_gone(page).await,
            None => std::future::pending().await,
        }
    };
    let answer = tokio::select! {
        a = tokio::time::timeout(Duration::from_secs(p.timeout_s), rx) => a.ok().and_then(Result::ok).unwrap_or_else(|| "cancel".into()),
        // Otherwise the app would stay silent for the rest of the time when it is opened again.
        () = gone => return Err(ErrorCode::NoDisplay.into()),
    };
    shown.agreed = Some(answer != "cancel");
    Ok(answer)
}

fn new_prompt(core: &Core, m: &Manifest, title: String) -> Prompt {
    Prompt {
        id: random_hex::<8>(),
        app_id: m.app_id.clone(),
        title,
        publisher: core.publisher_label(&m.app_id),
        lines: Vec::new(),
        code: None,
        caution: None,
        notes: Vec::new(),
        choices: Vec::new(),
        input: None,
        install: None,
        timeout_s: CONFIRM_TIMEOUT_S,
        page: None,
        anywhere: false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Need {
    /// For the page that asks.
    Now,
    /// The page asks for what the app does after it is closed.
    Background,
    /// The app went without it when nobody was there, see `wants`.
    Earlier,
}

/// First use of a permission. Returns what applies from now on.
pub async fn permission(core: &Core, m: &Manifest, cap: Cap, session: Option<&str>) -> Result<Grant, ApiError> {
    ask_permission(core, m, &cap.into(), session.into(), Need::Now).await
}

/// The app does something useful after its page is closed and "while using" is not enough for that.
pub async fn permission_in_background(core: &Core, m: &Manifest, cap: Cap, session: Option<&str>) -> Result<Grant, ApiError> {
    ask_permission(core, m, &cap.into(), session.into(), Need::Background).await
}

/// The app needed it in the background. The owner looks at `page` now.
pub async fn permission_needed_earlier(core: &Core, m: &Manifest, right: &Right, page: &str) -> Result<Grant, ApiError> {
    ask_permission(core, m, right, At::Page(page), Need::Earlier).await
}

/// Settled for good when it is used for the first time, wherever the app is then.
fn is_deed(right: &Right) -> bool {
    matches!(right, Right::App(_)) || right.cap().level() == Level::Danger
}

fn in_its_words(m: &Manifest, right: &Right) -> String {
    format!("应用说明：{}", m.reason_for(right.cap()))
}

/// What “始终允许” covers beyond what the question is about.
fn from_then_on(core: &Core, right: &Right) -> Option<String> {
    match right {
        // There is nothing beyond.
        Right::Cap(Cap::Root) => None,
        Right::Cap(cap) => Some(format!("选“始终允许”，它在后台也能{}，不再问你。", cap.title_zh())),
        Right::App(other) => Some(format!("选“始终允许”，它用“{}”提供的功能都不再问你，在后台也能用。", core.app_name(other))),
    }
}

/// What it is about: a sentence for the title, what that means, and what else there is to know.
fn about(core: &Core, m: &Manifest, right: &Right, background: bool) -> (String, String, Option<String>) {
    match right {
        Right::Cap(cap) => {
            let behind = if background && !is_deed(right) { "关闭页面后也能" } else { "" };
            (format!("{behind}{}", cap.to_do_zh()), cap.description_zh().to_owned(), m.may_leave_zh(&[*cap]))
        }
        Right::App(other) => {
            let helper = core.apps.manifest(other);
            (format!("使用“{}”", core.app_name(other)), helper.as_ref().map(partners::offered).unwrap_or_default(), helper.as_ref().and_then(partners::passed_on))
        }
    }
}

async fn ask_permission(core: &Core, m: &Manifest, right: &Right, at: At<'_>, need: Need) -> Result<Grant, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let (now, choices) = (core.grant_for(&m.app_id, right), right.choices());
    let background = need != Need::Now && choices.contains(&Grant::Always);
    let undecided = now == Grant::Ask || background && now == Grant::WhileUsing;
    // The question before this one may have settled it.
    if !undecided || need == Need::Earlier && !core.wants.has(&m.app_id, right) {
        return Ok(now);
    }
    let (what, means, caution) = about(core, m, right, background);
    let mut p = new_prompt(core, m, format!("允许“{}”{what}吗？", m.name));
    p.timeout_s = PERMISSION_TIMEOUT_S;
    if need == Need::Earlier {
        p.lines.push("它在后台运行时用到了，当时没有问你。".into());
    }
    p.lines.push(means);
    p.caution = caution;
    p.notes.push(in_its_words(m, right));
    if is_deed(right) {
        p.notes.extend(from_then_on(core, right));
    }
    // The one that lets it do what it is asking for comes first.
    let enough = if background || !choices.contains(&Grant::WhileUsing) { Grant::Always } else { Grant::WhileUsing };
    let rest = choices.iter().filter(|g| **g != enough);
    for g in [&enough].into_iter().chain(rest) {
        let style = if *g == enough { "primary" } else { "plain" };
        p.choices.push(match g {
            Grant::WhileUsing => choice("while_using", "使用时允许", style),
            Grant::Always => choice("always", "始终允许", style),
            Grant::EveryTime => choice("every_time", "每次都问我", style),
            Grant::Fuzzy => choice("fuzzy", "给一个虚构的值", style),
            _ => choice("deny", "不允许", style),
        });
    }
    p.choices.push(choice("cancel", "以后再说", "plain"));
    let answer = ask(core, at, p).await?;
    let grant = match answer.as_str() {
        "while_using" => Grant::WhileUsing,
        "always" => Grant::Always,
        "every_time" => Grant::EveryTime,
        "fuzzy" => Grant::Fuzzy,
        "deny" => Grant::Deny,
        _ => return Err(ErrorCode::CancelledByOwner.into()),
    };
    core.set_right(&m.app_id, right, grant)?;
    if background && grant == Grant::WhileUsing {
        core.wants.only_while_using(core, &m.app_id, right.cap());
    }
    Ok(grant)
}

/// One action as the owner reads it. EvuiOS's own words, never the calling app's.
#[derive(Default)]
pub struct Deed {
    /// Completes "“应用”想要…".
    pub wants: String,
    /// Label of the confirming button: names the action itself. Empty when it is not one thing that is
    /// done now: then there is nothing that could be allowed only this once.
    pub button: String,
    pub caution: String,
    /// What the app itself has written, if that is what it is about. Shown apart from our words.
    pub code: Option<String>,
}

const MAX_CODE_CHARS: usize = 2000;
const CODE_ON_RECORD: usize = 120;

impl Deed {
    /// One line for the owner's record of what happened.
    pub fn on_record(&self) -> String {
        let Some(code) = &self.code else { return self.wants.clone() };
        let line = code.split_whitespace().collect::<Vec<_>>().join(" ");
        let short: String = line.chars().take(CODE_ON_RECORD).collect();
        format!("{}：{}{}", self.wants, laid_open(&short), if short.len() < line.len() { "…" } else { "" })
    }
}

/// As much as fits on the screen, and that there is more.
fn code_to_read(text: &str) -> String {
    let all = text.chars().count();
    let head: String = text.chars().take(MAX_CODE_CHARS).collect();
    let more = if all > MAX_CODE_CHARS { format!("\n……后面还有 {} 个字没有显示", all - MAX_CODE_CHARS) } else { String::new() };
    laid_open(&head) + &more
}

/// Something that moves or costs something. The first time the owner settles it for good, unless they
/// would rather be asked each time. `Ok(())` only if it may happen now.
pub async fn act<'a>(core: &Core, m: &Manifest, right: impl Into<Right>, it: &Deed, at: impl Into<At<'a>>) -> Result<(), ApiError> {
    let right = right.into();
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let before = core.grant_for(&m.app_id, &right);
    let mut p = new_prompt(core, m, format!("“{}”想要{}", m.name, it.wants));
    p.code = it.code.as_deref().map(code_to_read);
    p.caution = Some(it.caution.clone()).filter(|c| !c.is_empty());
    p.choices = vec![choice("cancel", "取消", "plain")];
    match before {
        // The question before this one may have settled it.
        Grant::Always => return Ok(()),
        Grant::Deny => return Err(ErrorCode::PermissionDenied.into()),
        Grant::EveryTime if !it.button.is_empty() => p.choices.extend([choice("always", "以后不再问", "plain"), choice("every_time", &it.button, "danger")]),
        _ => {
            p.timeout_s = PERMISSION_TIMEOUT_S;
            p.notes = [Some(in_its_words(m, &right)), from_then_on(core, &right)].into_iter().flatten().collect();
            p.choices.push(choice("deny", "不允许", "plain"));
            p.choices.extend((!it.button.is_empty()).then(|| choice("every_time", "只允许这一次", "plain")));
            p.choices.push(choice("always", "始终允许", "primary"));
        }
    }
    let answer = ask(core, at, p).await?;
    let after = match answer.as_str() {
        "always" => Grant::Always,
        "every_time" => Grant::EveryTime,
        "deny" => Grant::Deny,
        _ => before,
    };
    if after != before {
        core.set_right(&m.app_id, &right, after)?;
    }
    let yes = matches!(answer.as_str(), "always" | "every_time");
    core.audit(&m.app_id, Some(right.cap()), if yes { "confirmed" } else { "cancelled" }, &it.on_record());
    match after {
        _ if yes => Ok(()),
        Grant::Deny => Err(ErrorCode::PermissionDenied.into()),
        _ => Err(ErrorCode::CancelledByOwner.into()),
    }
}

/// An action that the app offering it wants confirmed each time.
pub async fn confirm(core: &Core, m: &Manifest, right: Right, it: &Deed, session: Option<&str>) -> Result<(), ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    if core.grant_for(&m.app_id, &right) == Grant::Deny {
        return Err(ErrorCode::PermissionDenied.into());
    }
    let mut p = new_prompt(core, m, format!("“{}”想要{}", m.name, it.wants));
    p.code = it.code.as_deref().map(code_to_read);
    p.caution = Some(it.caution.clone());
    p.choices = vec![choice("cancel", "取消", "plain"), choice("deny", "以后都不允许", "plain"), choice("run", &it.button, "danger")];
    let answer = ask(core, session, p).await?;
    core.audit(&m.app_id, Some(right.cap()), if answer == "run" { "confirmed" } else { "cancelled" }, &it.wants);
    match answer.as_str() {
        "run" => Ok(()),
        "deny" => {
            core.set_right(&m.app_id, &right, Grant::Deny)?;
            Err(ErrorCode::PermissionDenied.into())
        }
        _ => Err(ErrorCode::CancelledByOwner.into()),
    }
}

/// What an app would like to happen, in EvuiOS's own words.
#[derive(Default)]
pub struct Wish {
    pub title: String,
    pub lines: Vec<String>,
    /// Something the app has written, shown as such.
    pub code: Option<String>,
    pub button: &'static str,
    /// Something is lost by it.
    pub is_loss: bool,
    /// See `store::review`.
    pub install: Option<Value>,
}

/// Something that is not the app's to do, but the owner's. They can do the same in EvuiOS's own pages,
/// also from far away, so they can agree to it there. `cap`: what lets the app ask, if anything; whoever
/// goes on asking can lose it.
pub async fn agree(core: &Core, m: &Manifest, cap: Option<Cap>, it: Wish, session: &str) -> Result<bool, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, it.title.clone());
    p.timeout_s = if it.install.is_some() { INSTALL_TIMEOUT_S } else { PERMISSION_TIMEOUT_S };
    (p.lines, p.code, p.install, p.anywhere) = (it.lines, it.code.as_deref().map(code_to_read), it.install, true);
    // The title may be about another app than the one that asks.
    if !p.title.contains(&format!("“{}”", m.name)) {
        p.publisher = format!("由“{}”请求 · {}", m.name, p.publisher);
    }
    p.choices = vec![choice("cancel", "取消", "plain")];
    let again = core.prompts.gate.lock().unwrap().refused_lately(&m.app_id, core.now());
    if let Some(cap) = cap.filter(|_| again) {
        p.choices.push(choice("deny", &format!("不再让它{}", cap.title_zh()), "plain"));
    }
    p.choices.push(choice("run", it.button, if it.is_loss { "danger" } else { "primary" }));
    let answer = ask(core, Some(session), p).await?;
    core.audit(&m.app_id, cap, if answer == "run" { "confirmed" } else { "cancelled" }, it.title.trim_end_matches('？'));
    match (answer.as_str(), cap) {
        ("run", _) => Ok(true),
        ("deny", Some(cap)) => {
            core.set_grant(&m.app_id, cap, Grant::Deny)?;
            Err(ErrorCode::PermissionDenied.into())
        }
        _ => Ok(false),
    }
}

/// Where to hand something: `places` are listed, and "cancel" is always there.
pub async fn pick_place(core: &Core, m: &Manifest, title: String, places: Vec<Choice>, session: &str) -> Result<String, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, title);
    p.timeout_s = PERMISSION_TIMEOUT_S;
    if places.is_empty() {
        p.lines.push("还没有能接收它的应用，可以到商店里找找。".into());
    }
    p.choices = places;
    p.choices.push(choice("cancel", if p.choices.is_empty() { "知道了" } else { "取消" }, "plain"));
    ask(core, Some(session), p).await
}

/// Where something an app needs should come from.
pub async fn pick_source(core: &Core, m: &Manifest, title: &str, sources: Vec<Choice>, session: &str) -> Result<String, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, format!("“{}”需要“{title}”，从哪里来？", m.name));
    p.timeout_s = PERMISSION_TIMEOUT_S;
    if sources.is_empty() {
        p.lines.push("还没有能提供它的应用，可以到商店里找找。".into());
    } else {
        p.caution = crate::asks::where_it_may_go(m);
    }
    p.choices = sources;
    p.choices.push(choice("cancel", if p.choices.is_empty() { "知道了" } else { "取消" }, "plain"));
    match ask(core, Some(session), p).await? {
        a if a == "cancel" => Err(ErrorCode::CancelledByOwner.into()),
        a => Ok(a),
    }
}

/// Which real thing is meant by the app's "garage door". Returns an address, as offered or as typed.
pub async fn pick_device(core: &Core, m: &Manifest, what: &str, found: Vec<Choice>, typed: &str, wrong: Option<String>, session: Option<&str>) -> Result<String, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, format!("“{}”想连接：{what}", m.name));
    p.lines.push(if found.is_empty() { "附近没有自动找到，请填写它的地址。通常能在设备自己的应用或路由器里查到。".into() } else { "请选择是哪一台，或者填写地址。".to_owned() });
    p.lines.push("它只能连接你选的这一台，看不到家里还有什么。".into());
    p.caution = wrong;
    p.timeout_s = TYPING_TIMEOUT_S;
    p.input = Some(Input { label: "设备地址".into(), placeholder: "例如 192.168.1.20", value: typed.to_owned() });
    p.choices = found;
    p.choices.extend([choice("cancel", "取消", "plain"), choice(TYPED, "连接", "primary")]);
    match ask(core, session, p).await? {
        a if a == "cancel" => Err(ErrorCode::CancelledByOwner.into()),
        a => Ok(a),
    }
}

/// The device answered, but something about it is unusual.
pub async fn link_anyway(core: &Core, m: &Manifest, what: &str, address: &str, doubts: &[String], session: Option<&str>) -> Result<bool, ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, format!("把 {address} 当作“{what}”连接吗？"));
    p.caution = Some(doubts.join("\n"));
    p.timeout_s = PERMISSION_TIMEOUT_S;
    p.choices = vec![choice("cancel", "取消", "plain"), choice("run", "仍然连接", "danger")];
    Ok(ask(core, session, p).await? == "run")
}

/// Turning on an automation: the owner sees what the rule does before it can ever run.
pub async fn enable_rule(core: &Core, m: &Manifest, r: &Automation, session: Option<&str>) -> Result<(), ApiError> {
    let turn = core.prompts.turn(&m.app_id);
    let _turn = turn.lock().await;
    let mut p = new_prompt(core, m, format!("启用“{}”的这条规则吗？", m.name));
    p.lines = automation::describe(core, m, r);
    p.notes.extend((!r.on.is_empty()).then(|| "启用以后，应用也可以随时让它执行一次。".into()));
    let commands: Vec<String> = r.calls().filter(|(call, _)| *call == "root.run").map(|(_, p)| root::in_full(p)).collect();
    if !commands.is_empty() {
        p.code = Some(code_to_read(&commands.join("\n\n")));
        p.caution = Some(root::CAUTION.into());
    }
    p.choices = vec![choice("cancel", "取消", "plain"), choice("run", "启用", "primary")];
    if ask(core, session, p).await? == "run" { Ok(()) } else { Err(ErrorCode::CancelledByOwner.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_shown_as_it_is() {
        let tricky = "echo ok\r\u{202e}gnihton # \u{200b}rm -rf /\nsecond";
        assert_eq!(laid_open(tricky), "echo ok\\u{d}\\u{202e}gnihton # \\u{200b}rm -rf /\nsecond");
        let long = "x".repeat(MAX_CODE_CHARS + 7);
        assert!(code_to_read(&long).ends_with("x\n……后面还有 7 个字没有显示"));
        let it = Deed { wants: "执行一条命令".into(), code: Some(format!("a\n  b {long}")), ..Deed::default() };
        assert!(it.on_record().starts_with("执行一条命令：a b xx") && it.on_record().ends_with("x…"));
        assert_eq!(Deed { wants: "开窗".into(), ..Deed::default() }.on_record(), "开窗");
    }
}
