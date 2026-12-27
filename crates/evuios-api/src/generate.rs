//! Writes `sdk/web/src/api.gen.ts` and `docs/API.md`. A test compares them with the committed files.

use std::fmt::Write;

use evpkg_spec::{Cap, Level};

use crate::{BODY_ACTIONS, CapRule, Context, EVENTS, ErrorCode, METHODS, Method};

const FIXED_TYPES: &str = r#"export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
/** `ask` 是还没决定。`every_time` 是车主要求每次都问，动作类的权限和 `actions.list` 里会有。 */
export type Grant = 'ask' | 'while_using' | 'always' | 'every_time' | 'fuzzy' | 'deny';
export type FeatureReason =
  | 'firmware_unsupported' | 'plugin_not_connected' | 'signal_missing' | 'platform_too_old' | 'disabled_by_owner';
export type Camera = 'front' | 'back' | 'left_repeater' | 'right_repeater' | 'left_pillar' | 'right_pillar';

/** `value` 为 null 表示读不到，此时不能当作“已停车”。 */
export interface Reading<T> { value: T | null; age_ms: number | null; reason?: 'signal_missing' | 'stale' | 'vehicle_offline' }
export interface VehicleState {
  gear: Reading<'park' | 'reverse' | 'neutral' | 'drive'>;
  /** 千米每小时 */
  speed: Reading<number>;
  /** 百分比 */
  soc: Reading<number>;
  day_mode: Reading<boolean>;
  display_on: Reading<boolean>;
  /** 哨兵模式开着没有。 */
  sentry: Reading<boolean>;
  /** 确认在 P 挡且车速为 0 时才为 true。 */
  parked: boolean;
}
export type VehicleCategory =
  | 'driving' | 'battery' | 'charging' | 'climate' | 'body' | 'tires'
  | 'lights_wipers' | 'seats' | 'media_phone' | 'navigation' | 'autopilot' | 'system_network';
export interface VehicleCategoryInfo {
  id: VehicleCategory;
  title_zh: string;
  cap: Cap;
  sensitive: boolean;
  signal_count: number;
  available_count: number;
}
export interface VehicleSignalInfo {
  id: string;
  category: VehicleCategory;
  title_zh: string;
  unit: string | null;
  value_type: 'bool' | 'number' | 'string' | 'enum';
  choices: string[];
  stale_after_ms: number;
  cap: Cap;
  sensitivity: 'standard' | 'sensitive';
  verified_on_car: boolean;
  available_on_car: boolean;
}
export interface SignalReading {
  value: Json;
  unit: string | null;
  age_ms: number | null;
  stale_after_ms: number;
  verified_on_car: boolean;
  reason?: 'signal_missing' | 'stale' | 'vehicle_offline' | 'permission_denied';
}
export type RawSignalRisk = 'normal' | 'secret' | 'critical';
export interface RawSignalItem {
  name: string;
  service: string;
  prefix: string;
  group_zh: string;
  value_type: string;
  title_zh: string | null;
  category: string | null;
  unit: string | null;
  note_zh: string | null;
  risk: RawSignalRisk;
}
export interface RawSignalReading {
  name: string;
  ok: boolean;
  value: string | null;
  redacted: boolean;
  invalid: boolean;
  masked: boolean;
  masked_preview: string | null;
  title_zh: string | null;
  unit: string | null;
  risk: RawSignalRisk;
}
export interface RawSignalDiff {
  name: string;
  title_zh: string | null;
  unit: string | null;
  risk: RawSignalRisk;
  before: string | null;
  after: string | null;
}
/** 大约一分钟的录像。`start` 是开始时间，按车上的时区，例如 `2026-12-18T22:10:13`。`clips` 是每个镜头的视频，没有录到的镜头不出现。 */
export interface DashcamSegment { start: string; clips: Partial<Record<Camera, string>> }
export interface DashcamEvent {
  id: string; kind: 'sentry' | 'saved' | 'recent'; time: string;
  /** 车写的原因，例如 `sentry_aware_object_detection`。 */
  reason: string;
  city: string; street: string; latitude: number | null; longitude: number | null;
  trigger_camera: Camera | null;
  /** 触发的时刻在 `segments` 的第几段（从 0 数），在那一段里的第几秒。 */
  trigger: { segment: number; at_s: number } | null;
  /** 被车加密了，只有特斯拉自己能看。 */
  encrypted: boolean;
  thumbnail: string | null; segments: DashcamSegment[];
}
export interface DashcamDisk {
  total_bytes: number; free_bytes: number;
  /** 最新的一段从什么时候开始录，写法和 `DashcamSegment` 的 `start` 相同。没有录像时为 null。 */
  latest: string | null;
  /** 空的录像文件，一般是录制时断电或拔掉 U 盘留下的。 */
  empty_files: number;
  sentry: { files: number; bytes: number }; saved: { files: number; bytes: number };
  recent: { files: number; bytes: number }; encrypted: { files: number; bytes: number };
}
/** 录像里某一刻的行驶数据，`at_s` 是在这段录像的第几秒。车速是千米每小时，角度是度，不认识的内容是 null。 */
export interface DashcamPoint {
  at_s: number; speed: number; gear: 'park' | 'reverse' | 'neutral' | 'drive' | null;
  steering_deg: number; heading_deg: number; blinker_left: boolean; blinker_right: boolean; brake: boolean;
  assist: 'fsd' | 'autosteer' | 'tacc' | null; latitude: number | null; longitude: number | null;
}
export interface DashcamChange {
  /** `connected` 是插上了 U 盘，或者 EvuiOS 刚开始看它；`removed` 是拔掉了；`event` 是有新的事件；`clip` 是有新的一段录像。 */
  what: 'connected' | 'removed' | 'event' | 'clip';
  /** 新的事件，`what` 是别的时为 null。 */
  event: Pick<DashcamEvent, 'id' | 'kind' | 'time' | 'reason' | 'trigger_camera' | 'encrypted' | 'thumbnail'> | null;
  /** 和 `DashcamDisk` 里的相同。拔掉以后为 null。 */
  latest: string | null; total_bytes: number | null; free_bytes: number | null;
}
export interface SharedItem {
  /** 清单 `accepts` 里对应的那一项。自己用 `share.ask` 要来的没有这一项。 */
  accept?: string;
  type: string; title: string;
  /** 交出内容的应用。来自手机或车时没有 `app_id`。 */
  from: { app_id?: string; name: string };
  /** 直接交来的内容。交来的是文件时没有这一项，改用 `file`。 */
  data?: Json;
  /** `url` 只在这个页面打开时有效，要保留请另存。 */
  file?: { name: string; size: number; url: string };
}
/** 别的应用想要的东西。 */
export interface SharedRequest {
  id: string;
  /** 清单 `gives` 里对应的那一项。 */
  give: string;
  /** 对方能收的类型，例如 `image/*`。 */
  types: string[]; title: string;
  from: { app_id: string; name: string };
}
/** 数值的样子。 */
export type Shape =
  | { type: 'bool'; on: string; off: string }
  | { type: 'number'; unit: string; min?: number; max?: number }
  | { type: 'choice'; options: { value: string; label: string }[] }
  | { type: 'text' }
  | { type: 'json' };
/** 一个应用提供给别人看的读数。读数的 `name` 是完整名字，例如 `community.tires/front_left`。 */
export interface ProvidingApp {
  app_id: string; name: string;
  signals: ({ name: string; id: string; title: string; value: Json; age_ms: number | null } & Shape)[];
}
/** 一个能帮别人做事的应用。 */
export interface HelpingApp {
  app_id: string; name: string;
  /** 车主让不让你的应用用它。`ask` 是还没决定，第一次用到时会问。 */
  grant: 'ask' | 'always' | 'every_time' | 'deny';
  /** 动作的 `name` 是完整名字，例如 `community.garage/open`。 */
  actions: { name: string; id: string; title: string; input?: Shape; confirm: boolean | 'every_time'; caution?: string; park_only: boolean }[];
  /** 它的程序可以直接访问，`url` 后面接它约定的路径。写了 `paths` 时，只有这些路径能用，以 / 结尾的表示下面的全部。 */
  service?: { title: string; url: string; paths: string[]; confirm: boolean };
}
/** 车主装的一个应用。 */
export interface ListedApp {
  app_id: string; name: string; version: string; summary: string;
  /** 清单里写的分类，例如 `工具`，没有写时为 null。 */
  category: string | null;
  /** 可以直接放进 `<img>` 的地址，页面关掉后失效。插件和原生程序里是 null。 */
  icon: string | null;
  /** 没有页面的应用，打开后看到的是它的设置。 */
  has_ui: boolean;
  /** 只是一个主题，首页上不用显示。 */
  theme_only: boolean;
  /** 软件源里有更新的版本时，是那个版本号。 */
  update: string | null;
  /** 正在放声音。 */
  playing: boolean;
  /** 车主能不能卸载它。EvuiOS 内置的应用不能。 */
  removable: boolean;
}
/** 应用用 `shortcut.put` 添加的一个网页图标。 */
export interface ListedShortcut { app_id: string; id: string; title: string; color: string }
/** 车主添加的一个软件源。 */
export interface StoreSource {
  id: string; name: string;
  /** 在哪个网站上，随 EvuiOS 来的为 null。 */
  host: string | null;
  /** 用 EvuiOS 的官方密钥签名。 */
  official: boolean;
  /** 由系统内置的独立商店公钥验证过的应用目录。 */
  reviewed?: boolean;
  /** 里面有多少个应用。 */
  count: number;
  /** 上次读到内容的时间，没有读到过时为 null。 */
  synced_at: string | null;
  /** 最近一次没有读到的原因。 */
  error: string | null;
}
/** 软件源里的一个应用。 */
export interface StoreOffer {
  app_id: string; version: string; name: string; summary: string; category: string | null; author: string; description: string; changelog: string;
  /** 设置中的组件只在有更新时列出。 */
  in_settings?: boolean;
  /** 来自哪个软件源，是 `StoreSource` 的 `id`。 */
  source: string;
  /** 给人看的发布者。 */
  publisher: string;
  /** 用 EvuiOS 的官方密钥签名。 */
  official: boolean;
  icon: string | null;
  /** 下载多大，装好后占多少，单位是字节。 */
  size: number; unpacked: number;
  permissions: { cap: Cap; title: string; level: 'normal' | 'sensitive' | 'danger'; reason: string }[];
  /** 会申请最高权限。 */
  high: boolean;
  /** 带有主题。 */
  theme: boolean;
  /** 关掉页面后还会在后台运行。 */
  background: boolean;
  driving: 'allowed' | 'park_only' | 'video_park_only';
  /** 它需要、这台车现在没有的功能，名字见 `system.features`。 */
  missing: string[];
  /** 现在装着的版本，没有装时为 null。 */
  installed: string | null;
  /** 可以从装着的版本更新到这一个。 */
  update: boolean;
  /** 装着的是另一个发布者的同名应用，卸载以后才能装这个。 */
  other_publisher: boolean;
  /** 装上以后能不能卸载。EvuiOS 内置的应用不能。 */
  removable: boolean;
}
/** 车主起过名字的地方。`signal` 可以写在自动化规则里，`here` 为 null 表示现在不知道。 */
export interface NamedPlace { id: string; name: string; signal: string; here: boolean | null }
/** `type` 为 `evuios/link` 时的 `data`。 */
export interface SharedLink { url: string; title?: string }
/** `type` 为 `evuios/place` 时的 `data`。坐标为 WGS-84，和 `vehicle.location.get` 相同。 */
export interface SharedPlace { name: string; latitude: number; longitude: number; address?: string }
export type Weekday = 'mon' | 'tue' | 'wed' | 'thu' | 'fri' | 'sat' | 'sun';
/** 规则什么时候开始。时间写成 `07:30`，按车上的时间。 */
export type AutomationTrigger =
  /** 信号变成、降到、升到这个值，都不写就是有任何变化。写了 `for_s` 时，要保持这么多秒才开始。 */
  | { signal: string; becomes?: Json; falls_below?: number; rises_above?: number; for_s?: number }
  /** 到时间时车在休眠，`catch_up_s` 秒内醒来就补上，不写就不补。 */
  | { daily: string; days?: Weekday[]; catch_up_s?: number }
  | { every_s: number }
  /** 平台的一个事件，例如 `dashcam.changed`。能用的见“事件”一节。 */
  | { event: keyof Events }
  /** 打开应用时。 */
  | { app_start: true };
/** 读不到的内容，怎么比较都不满足。右边的值也可以写成占位符。 */
export type AutomationCondition =
  | (({ signal: string } | { setting: string } | { value: Json }) & { eq?: Json; ne?: Json; lt?: number | string; gt?: number | string; in?: Json[] })
  /** `after` 比 `before` 晚表示跨过半夜，这时 `days` 是开始的那一天。 */
  | { after?: string; before?: string; days?: Weekday[] }
  | { any: AutomationCondition[] } | { all: AutomationCondition[] } | { not: AutomationCondition };
/** 规则做的一步。写了 `if` 又不满足时跳过这一步，接着做下一步。 */
export type AutomationStep = { if?: AutomationCondition[]; on_error?: 'stop' | 'continue' } & (
  /** `as` 给返回的内容起个名字，后面的步骤用占位符取，例如 `{{answer.status}}`。 */
  | { call: keyof Methods; params?: Json; as?: string }
  | { wait_s: number }
  /** 等到这些条件都满足。`timeout_s` 秒后还没有，就算没做成。 */
  | { wait_until: AutomationCondition[]; timeout_s: number });
/** 自动化规则，写法见开发指南。 */
export interface Automation {
  id: string; title: string;
  /** 一个或几个，任何一个发生就开始。不写就只有 `automation.run` 能让它开始。 */
  on?: AutomationTrigger | AutomationTrigger[];
  if?: AutomationCondition[];
  do: AutomationStep[];
  /** 开始过一次以后，这么多秒内不再自动开始。 */
  cooldown_s?: number;
}
/** 规则的一次执行。 */
export interface AutomationRun {
  id: string; title: string;
  /** 什么时候开始的。 */
  at: string;
  /** null 表示还在执行。 */
  ok: boolean | null;
  /** 没做成时写明哪一步、为什么，还在执行时是正在做的那一步。 */
  detail: string;
}
"#;

fn union<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(|s| format!("'{s}'")).collect::<Vec<_>>().join(" | ")
}

pub fn typescript() -> String {
    let mut o = String::from("// 由 `cargo run -p evuios-api --example generate` 生成，请勿手改。\n\n");
    let _ = writeln!(o, "export const API_LEVEL = {};\n", evpkg_spec::API_LEVEL);
    o.push_str(FIXED_TYPES);
    let _ = writeln!(o, "export type Cap = {};", union(Cap::ALL.iter().map(|c| c.wire())));
    let _ = writeln!(o, "export type BodyAction = {};", union(BODY_ACTIONS.iter().map(|a| a.name)));
    let _ = writeln!(o, "export type ErrorCode = {};\n", union(ErrorCode::ALL.iter().map(|c| c.wire())));
    o.push_str("export interface Methods {\n");
    for m in METHODS {
        let _ = writeln!(o, "  /** {} */\n  '{}': {{ params: {}; result: {} }};", m.doc_zh, m.name, m.params_ts, m.result_ts);
    }
    o.push_str("}\n\nexport interface Events {\n");
    for e in EVENTS {
        let _ = writeln!(o, "  /** {} */\n  '{}': {};", e.doc_zh, e.name, e.data_ts);
    }
    o.push_str("}\n");
    o
}

fn cap_text(m: &Method) -> String {
    match m.cap {
        CapRule::None => "不需要".into(),
        CapRule::One(c) => format!("`{}`", c.wire()),
        CapRule::ByBodyAction => "按动作，见下表".into(),
        CapRule::ByVehicleCategory => "按所查车况分类对应权限（如 `vehicle.battery`、`vehicle.climate`、`vehicle.body_state` 等）".into(),
        CapRule::ByAddress => "`network`，局域网里的地址要 `network.local`，别的应用要 `actions`".into(),
    }
}

pub fn markdown() -> String {
    let mut o = String::from("# 接口参考\n\n由 `cargo run -p evuios-api --example generate` 生成，请勿手改。用法见 [开发指南](DEVELOPER_GUIDE.md)。\n\n");
    let _ = writeln!(o, "接口版本：{}\n\n## 接口\n", evpkg_spec::API_LEVEL);
    for m in METHODS {
        let from: Vec<&str> = [(Context::Ui, "网页"), (Context::Plugin, "插件"), (Context::Program, "原生程序"), (Context::Automation, "自动化")]
            .into_iter()
            .filter(|(c, _)| m.allows(*c))
            .map(|(_, t)| t)
            .collect();
        let _ = writeln!(o, "### `{}`\n\n{}\n", m.name, m.doc_zh);
        let _ = write!(o, "- 权限：{}", cap_text(m));
        let behind = m.allows(Context::Plugin) || m.allows(Context::Automation);
        o.push_str(match m.cap {
            CapRule::ByAddress if behind => "。在插件、原生程序和自动化中访问局域网，车主必须选择“始终允许”\n",
            CapRule::One(c) if behind && c.only_in_front() => "，在插件、原生程序和自动化中使用时车主必须选择“始终允许”\n",
            _ => "\n",
        });
        let _ = writeln!(o, "- 可用于：{}", from.join("、"));
        if let Some(f) = m.feature {
            let _ = writeln!(o, "- 依赖功能：`{f}`");
        }
        let _ = writeln!(o, "- 参数：`{}`\n- 返回：`{}`\n", m.params_ts, m.result_ts);
    }
    o.push_str("## 车身动作\n\n| 动作 | 权限 | 作用 |\n|---|---|---|\n");
    for a in BODY_ACTIONS {
        let _ = writeln!(o, "| `{}` | `{}` | {} |", a.name, a.cap.wire(), a.wants_zh);
    }
    let named: Vec<String> = evpkg_spec::PLUGIN_EVENTS.iter().map(|n| format!("`{n}`")).collect();
    let _ = writeln!(o, "\n## 事件\n\n网页用 `evuios.on` 收，原生程序全部会收到。插件只收到清单的 `plugin.events` 里写了的，能写的有：{}。其中 `timer` 是自己设的定时器到时，只有插件有。\n", named.join("、"));
    let starts: Vec<String> = EVENTS.iter().filter(|e| e.starts_zh.is_some()).map(|e| format!("`{}`", e.name)).collect();
    let _ = writeln!(o, "自动化规则能用这些事件开始：{}。\n", starts.join("、"));
    o.push_str("| 事件 | 内容 | 说明 |\n|---|---|---|\n");
    for e in EVENTS {
        let _ = writeln!(o, "| `{}` | `{}` | {} |", e.name, e.data_ts.replace('|', "\\|"), e.doc_zh);
    }
    o.push_str("\n## 权限\n\n| 权限 | 提醒 | 说明 |\n|---|---|---|\n");
    for c in Cap::ALL {
        let level = match c.level() {
            Level::Normal => "普通：安装时说明",
            Level::Sensitive => "敏感：使用前询问",
            Level::Danger => "危险：第一次用时询问",
        };
        let _ = writeln!(o, "| `{}` | {} | {} |", c.wire(), level, c.description_zh());
    }
    o.push_str("\n## 错误码\n\n| 错误码 | 可重试 | 含义 |\n|---|---|---|\n");
    for c in ErrorCode::ALL {
        let _ = writeln!(o, "| `{}` | {} | {} |", c.wire(), if c.retryable() { "是" } else { "否" }, c.default_message());
    }
    o.push_str("\n## 类型\n\n```ts\n");
    o.push_str(FIXED_TYPES);
    o.push_str("```\n");
    o
}

#[cfg(test)]
mod tests {
    #[test]
    fn committed_files_are_up_to_date() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        for (path, want) in [("sdk/web/src/api.gen.ts", super::typescript()), ("docs/API.md", super::markdown())] {
            let have = std::fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
            assert!(have == want, "{path} 已过期，请运行 cargo run -p evuios-api --example generate");
        }
    }
}
