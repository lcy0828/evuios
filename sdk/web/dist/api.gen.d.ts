export declare const API_LEVEL = 1;
export type Json = null | boolean | number | string | Json[] | {
    [key: string]: Json;
};
/** `ask` 是还没决定。`every_time` 是车主要求每次都问，动作类的权限和 `actions.list` 里会有。 */
export type Grant = 'ask' | 'while_using' | 'always' | 'every_time' | 'fuzzy' | 'deny';
export type FeatureReason = 'firmware_unsupported' | 'plugin_not_connected' | 'signal_missing' | 'platform_too_old' | 'disabled_by_owner';
export type Camera = 'front' | 'back' | 'left_repeater' | 'right_repeater' | 'left_pillar' | 'right_pillar';
/** `value` 为 null 表示读不到，此时不能当作“已停车”。 */
export interface Reading<T> {
    value: T | null;
    age_ms: number | null;
    reason?: 'signal_missing' | 'stale' | 'vehicle_offline';
}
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
export type VehicleCategory = 'driving' | 'battery' | 'charging' | 'climate' | 'body' | 'tires' | 'lights_wipers' | 'seats' | 'media_phone' | 'navigation' | 'autopilot' | 'system_network';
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
export interface DashcamSegment {
    start: string;
    clips: Partial<Record<Camera, string>>;
}
export interface DashcamEvent {
    id: string;
    kind: 'sentry' | 'saved' | 'recent';
    time: string;
    /** 车写的原因，例如 `sentry_aware_object_detection`。 */
    reason: string;
    city: string;
    street: string;
    latitude: number | null;
    longitude: number | null;
    trigger_camera: Camera | null;
    /** 触发的时刻在 `segments` 的第几段（从 0 数），在那一段里的第几秒。 */
    trigger: {
        segment: number;
        at_s: number;
    } | null;
    /** 被车加密了，只有特斯拉自己能看。 */
    encrypted: boolean;
    thumbnail: string | null;
    segments: DashcamSegment[];
}
export interface DashcamDisk {
    total_bytes: number;
    free_bytes: number;
    /** 最新的一段从什么时候开始录，写法和 `DashcamSegment` 的 `start` 相同。没有录像时为 null。 */
    latest: string | null;
    /** 空的录像文件，一般是录制时断电或拔掉 U 盘留下的。 */
    empty_files: number;
    sentry: {
        files: number;
        bytes: number;
    };
    saved: {
        files: number;
        bytes: number;
    };
    recent: {
        files: number;
        bytes: number;
    };
    encrypted: {
        files: number;
        bytes: number;
    };
}
/** 录像里某一刻的行驶数据，`at_s` 是在这段录像的第几秒。车速是千米每小时，角度是度，不认识的内容是 null。 */
export interface DashcamPoint {
    at_s: number;
    speed: number;
    gear: 'park' | 'reverse' | 'neutral' | 'drive' | null;
    steering_deg: number;
    heading_deg: number;
    blinker_left: boolean;
    blinker_right: boolean;
    brake: boolean;
    assist: 'fsd' | 'autosteer' | 'tacc' | null;
    latitude: number | null;
    longitude: number | null;
}
export interface DashcamChange {
    /** `connected` 是插上了 U 盘，或者 EvuiOS 刚开始看它；`removed` 是拔掉了；`event` 是有新的事件；`clip` 是有新的一段录像。 */
    what: 'connected' | 'removed' | 'event' | 'clip';
    /** 新的事件，`what` 是别的时为 null。 */
    event: Pick<DashcamEvent, 'id' | 'kind' | 'time' | 'reason' | 'trigger_camera' | 'encrypted' | 'thumbnail'> | null;
    /** 和 `DashcamDisk` 里的相同。拔掉以后为 null。 */
    latest: string | null;
    total_bytes: number | null;
    free_bytes: number | null;
}
export interface SharedItem {
    /** 清单 `accepts` 里对应的那一项。自己用 `share.ask` 要来的没有这一项。 */
    accept?: string;
    type: string;
    title: string;
    /** 交出内容的应用。来自手机或车时没有 `app_id`。 */
    from: {
        app_id?: string;
        name: string;
    };
    /** 直接交来的内容。交来的是文件时没有这一项，改用 `file`。 */
    data?: Json;
    /** `url` 只在这个页面打开时有效，要保留请另存。 */
    file?: {
        name: string;
        size: number;
        url: string;
    };
}
/** 别的应用想要的东西。 */
export interface SharedRequest {
    id: string;
    /** 清单 `gives` 里对应的那一项。 */
    give: string;
    /** 对方能收的类型，例如 `image/*`。 */
    types: string[];
    title: string;
    from: {
        app_id: string;
        name: string;
    };
}
/** 数值的样子。 */
export type Shape = {
    type: 'bool';
    on: string;
    off: string;
} | {
    type: 'number';
    unit: string;
    min?: number;
    max?: number;
} | {
    type: 'choice';
    options: {
        value: string;
        label: string;
    }[];
} | {
    type: 'text';
} | {
    type: 'json';
};
/** 一个应用提供给别人看的读数。读数的 `name` 是完整名字，例如 `community.tires/front_left`。 */
export interface ProvidingApp {
    app_id: string;
    name: string;
    signals: ({
        name: string;
        id: string;
        title: string;
        value: Json;
        age_ms: number | null;
    } & Shape)[];
}
/** 一个能帮别人做事的应用。 */
export interface HelpingApp {
    app_id: string;
    name: string;
    /** 车主让不让你的应用用它。`ask` 是还没决定，第一次用到时会问。 */
    grant: 'ask' | 'always' | 'every_time' | 'deny';
    /** 动作的 `name` 是完整名字，例如 `community.garage/open`。 */
    actions: {
        name: string;
        id: string;
        title: string;
        input?: Shape;
        confirm: boolean | 'every_time';
        caution?: string;
        park_only: boolean;
    }[];
    /** 它的程序可以直接访问，`url` 后面接它约定的路径。写了 `paths` 时，只有这些路径能用，以 / 结尾的表示下面的全部。 */
    service?: {
        title: string;
        url: string;
        paths: string[];
        confirm: boolean;
    };
}
/** 车主装的一个应用。 */
export interface ListedApp {
    app_id: string;
    name: string;
    version: string;
    summary: string;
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
export interface ListedShortcut {
    app_id: string;
    id: string;
    title: string;
    color: string;
}
/** 车主添加的一个软件源。 */
export interface StoreSource {
    id: string;
    name: string;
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
    app_id: string;
    version: string;
    name: string;
    summary: string;
    category: string | null;
    author: string;
    description: string;
    changelog: string;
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
    size: number;
    unpacked: number;
    permissions: {
        cap: Cap;
        title: string;
        level: 'normal' | 'sensitive' | 'danger';
        reason: string;
    }[];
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
export interface NamedPlace {
    id: string;
    name: string;
    signal: string;
    here: boolean | null;
}
/** `type` 为 `evuios/link` 时的 `data`。 */
export interface SharedLink {
    url: string;
    title?: string;
}
/** `type` 为 `evuios/place` 时的 `data`。坐标为 WGS-84，和 `vehicle.location.get` 相同。 */
export interface SharedPlace {
    name: string;
    latitude: number;
    longitude: number;
    address?: string;
}
export type Weekday = 'mon' | 'tue' | 'wed' | 'thu' | 'fri' | 'sat' | 'sun';
/** 规则什么时候开始。时间写成 `07:30`，按车上的时间。 */
export type AutomationTrigger = 
/** 信号变成、降到、升到这个值，都不写就是有任何变化。写了 `for_s` 时，要保持这么多秒才开始。 */
{
    signal: string;
    becomes?: Json;
    falls_below?: number;
    rises_above?: number;
    for_s?: number;
}
/** 到时间时车在休眠，`catch_up_s` 秒内醒来就补上，不写就不补。 */
 | {
    daily: string;
    days?: Weekday[];
    catch_up_s?: number;
} | {
    every_s: number;
}
/** 平台的一个事件，例如 `dashcam.changed`。能用的见“事件”一节。 */
 | {
    event: keyof Events;
}
/** 打开应用时。 */
 | {
    app_start: true;
};
/** 读不到的内容，怎么比较都不满足。右边的值也可以写成占位符。 */
export type AutomationCondition = (({
    signal: string;
} | {
    setting: string;
} | {
    value: Json;
}) & {
    eq?: Json;
    ne?: Json;
    lt?: number | string;
    gt?: number | string;
    in?: Json[];
})
/** `after` 比 `before` 晚表示跨过半夜，这时 `days` 是开始的那一天。 */
 | {
    after?: string;
    before?: string;
    days?: Weekday[];
} | {
    any: AutomationCondition[];
} | {
    all: AutomationCondition[];
} | {
    not: AutomationCondition;
};
/** 规则做的一步。写了 `if` 又不满足时跳过这一步，接着做下一步。 */
export type AutomationStep = {
    if?: AutomationCondition[];
    on_error?: 'stop' | 'continue';
} & (
/** `as` 给返回的内容起个名字，后面的步骤用占位符取，例如 `{{answer.status}}`。 */
{
    call: keyof Methods;
    params?: Json;
    as?: string;
} | {
    wait_s: number;
}
/** 等到这些条件都满足。`timeout_s` 秒后还没有，就算没做成。 */
 | {
    wait_until: AutomationCondition[];
    timeout_s: number;
});
/** 自动化规则，写法见开发指南。 */
export interface Automation {
    id: string;
    title: string;
    /** 一个或几个，任何一个发生就开始。不写就只有 `automation.run` 能让它开始。 */
    on?: AutomationTrigger | AutomationTrigger[];
    if?: AutomationCondition[];
    do: AutomationStep[];
    /** 开始过一次以后，这么多秒内不再自动开始。 */
    cooldown_s?: number;
}
/** 规则的一次执行。 */
export interface AutomationRun {
    id: string;
    title: string;
    /** 什么时候开始的。 */
    at: string;
    /** null 表示还在执行。 */
    ok: boolean | null;
    /** 没做成时写明哪一步、为什么，还在执行时是正在做的那一步。 */
    detail: string;
}
export type Cap = 'vehicle.state' | 'vehicle.battery' | 'vehicle.climate' | 'vehicle.body_state' | 'vehicle.cabin' | 'vehicle.media' | 'vehicle.navigation' | 'vehicle.assist' | 'vehicle.diagnostics' | 'vehicle.raw.read' | 'vehicle.raw.write' | 'network' | 'network.local' | 'notify' | 'media_keys' | 'dashcam' | 'camera.live' | 'location' | 'places' | 'vin' | 'signals' | 'actions' | 'devices' | 'apps' | 'install' | 'body.windows' | 'body.charge_port' | 'body.trunk' | 'body.locks' | 'body.sentry' | 'keep_awake' | 'ota_block' | 'root';
export type BodyAction = 'vent_windows' | 'close_windows' | 'open_charge_port' | 'open_rear_trunk' | 'open_frunk' | 'lock_doors' | 'unlock_doors' | 'sentry_on' | 'sentry_off';
export type ErrorCode = 'permission_required' | 'permission_denied' | 'not_declared' | 'not_supported' | 'not_parked' | 'vehicle_offline' | 'vehicle_rejected' | 'timeout' | 'quota_exceeded' | 'rate_limited' | 'invalid_params' | 'network_blocked' | 'network_failed' | 'device_not_linked' | 'device_away' | 'cancelled_by_owner' | 'no_display' | 'disconnected' | 'session_expired' | 'app_failed' | 'install_failed' | 'internal';
export interface Methods {
    /** 平台和应用的版本，以及车上的时区。`remote` 表示当前从手机或电脑远程打开，`home` 表示车主把你的应用设成了首页。`utc_offset_s` 是车上的时间比 UTC 早多少秒，西半球是负数。插件和原生程序要知道当地几点，用现在的时间加上它，不要用系统的时区，车机系统的时区不一定跟着车走。`timezone` 是时区的名字，例如 `Asia/Shanghai`，还没有在车机屏幕上打开过 EvuiOS 时为 null。 */
    'system.info': {
        params: {};
        result: {
            platform_version: string;
            api: number;
            app_id: string;
            app_version: string;
            remote: boolean;
            home: boolean;
            timezone: string | null;
            utc_offset_s: number;
        };
    };
    /** 这台车现在能用哪些功能，不能用时附原因。先查这里，再决定显示哪些按钮。每个车身动作单独一项，例如 `vehicle.body.open_frunk`。 */
    'system.features': {
        params: {};
        result: Record<string, {
            available: boolean;
            reason?: FeatureReason;
        }>;
    };
    /** 应用声明过的每项权限目前的授权情况。 */
    'permissions.status': {
        params: {};
        result: Record<string, Grant>;
    };
    /** 由系统弹窗向车主申请一项权限，等车主选择后返回。页面关闭后还要用时传 `background: true`，会申请“始终允许”。插件和原生程序不能当场弹窗：申请或者用到还没得到的权限时会收到 `permission_required`，EvuiOS 记下来，车主下次打开 EvuiOS 或这个应用时再问，答复用 `permission.changed` 送来。 */
    'permissions.request': {
        params: {
            cap: Cap;
            background?: boolean;
        };
        result: {
            grant: Grant;
        };
    };
    /** 当前车辆状态。读不到的信号为 null，表示不知道，不能当成已停车。 */
    'vehicle.state.get': {
        params: {};
        result: VehicleState;
    };
    /** 12 类中文车况注册表：每项信号的中文名称、分类、单位、时效、所需权限和本车可用情况。不含实时数值，不需要权限。 */
    'vehicle.catalog': {
        params: {};
        result: {
            categories: VehicleCategoryInfo[];
            signals: VehicleSignalInfo[];
        };
    };
    /** 按分类或信号标识读取扩展车况读数。读不到的信号为 null，并附原因、单位和新鲜度。敏感分类和敏感字段需先经车主授权，被单独关闭的敏感字段返回 null 并标明 `permission_denied`。 */
    'vehicle.signals.get': {
        params: {
            category?: VehicleCategory;
            ids?: string[];
        };
        result: {
            readings: Record<string, SignalReading>;
        };
    };
    /** 检索车机总线上的全部原始变量目录（涵盖 6000 多项跨服务变量），支持按服务源、前缀、中英文名称和当前值筛选与分页，并附带可独立更新的中文词典翻译与风险级别。 */
    'vehicle.raw.index': {
        params: {
            query?: string;
            service?: string;
            prefix?: string;
            value_contains?: string;
            refresh?: boolean;
            offset?: number;
            limit?: number;
        };
        result: {
            total: number;
            offset: number;
            limit: number;
            services: string[];
            prefixes: string[];
            dict_entries: number;
            items: RawSignalItem[];
        };
    };
    /** 按需批量读取任意原始车况变量（单次最多 120 项，支持全部前缀）。密钥类字段默认打码显示，`reveal_secrets: true` 时展开原文；原车主动隐藏的字段标记 `redacted: true`。 */
    'vehicle.raw.read': {
        params: {
            names: string[];
            reveal_secrets?: boolean;
        };
        result: {
            readings: Record<string, RawSignalReading>;
        };
    };
    /** 变化捕捉模式：`start` 记录当前变量基线，`compare` 对比并只返回刚才发生变化的变量清单，`clear` 清理基线快照。 */
    'vehicle.raw.diff': {
        params: {
            action: 'start' | 'compare' | 'clear';
            snapshot_id?: string;
            names?: string[];
            prefix?: string;
            service?: string;
        };
        result: {
            snapshot_id: string;
            count: number;
            changed: RawSignalDiff[];
        };
    };
    /** 向车机总线写入任意原始车况变量。仅限车机屏幕且 P 挡停稳时执行，写前自动记录原值以便一键恢复原厂默认。高危行车或安全相关变量需先在「设置 → 高级」解锁，且每次写入均需强确认。 */
    'vehicle.raw.write': {
        params: {
            name: string;
            value: string;
        };
        result: {
            outcome: 'confirmed' | 'written';
            prev: string | null;
            now: string | null;
            ledger_tracked: boolean;
            risk: RawSignalRisk;
        };
    };
    /** 执行一个车身动作。每类动作第一次用时由系统问车主，同意后不再问，在后台也能用；车主也可以选每次都问。插件和原生程序第一次用、又没有人看着屏幕时返回 `permission_required`，EvuiOS 记下来，以后再问。充电口、备箱、门锁和哨兵模式只在 P 挡、车速为 0 时执行，车窗不限。`written` 只表示已发送，不代表已完成：哨兵模式要过一两秒，看 `vehicle.state` 里的 `sentry`。 */
    'vehicle.body.command': {
        params: {
            action: BodyAction;
        };
        result: {
            outcome: 'confirmed' | 'written';
        };
    };
    /** 车辆位置。`fuzzy` 为 true 时不是真的：车主选了“给一个虚构的值”。 */
    'vehicle.location.get': {
        params: {};
        result: {
            latitude: number;
            longitude: number;
            fuzzy: boolean;
            age_ms: number;
        };
    };
    /** 车主起过名字的地方，以及车现在在不在。`home` 是家，`work` 是公司，车主没有设置时不会出现。`here` 为 null 表示现在不知道。之后的变化看 `places.changed`。 */
    'places.list': {
        params: {};
        result: {
            places: NamedPlace[];
        };
    };
    /** 车架号。`fuzzy` 为 true 时是虚构的号码。 */
    'vehicle.vin.get': {
        params: {};
        result: {
            vin: string;
            fuzzy: boolean;
        };
    };
    /** 打开一路实时画面，返回视频流地址。SDK 的 `camera.attach` 可以直接显示，`camera.snapshot` 取一张图片。车主选“始终允许”时，页面切到后台也不断开。 */
    'camera.live.open': {
        params: {
            camera: Camera;
        };
        result: {
            url: string;
            format: 'evuios-h264-v1';
        };
    };
    /** 多画面共用一个连接。用 `camera.grid` 将每个机位显示在各自的画布上。支持的车机只将左右 B 柱裁剪后送出，点单个镜头仍可看原分辨率。 */
    'camera.live.grid': {
        params: {
            layout: 'pillars' | 'four' | 'six';
        };
        result: {
            url: string;
            format: 'evuios-grid-v1';
        };
    };
    /** U 盘里的哨兵事件和保存的片段，还有一直在录的最近录像（`kind` 为 `recent`，一天算一个）。新的在前，一次给 `limit` 个（默认 40，最多 1000），更早的把最后一个的 `id` 写进 `before` 再取。没有插 U 盘时返回 `vehicle_offline`，不会是空的列表：车一休眠 U 盘就断电，醒来要过一会儿才挂上，别当成录像都删了。车没有写明的内容是空字符串或 null；只有记录、没有录像的事件，`segments` 是空的。在哪里拍的属于车辆位置：没有 `location` 权限，或者车主选了虚构位置时，`city` 和 `street` 是空字符串，`latitude` 和 `longitude` 是 null。在插件和原生程序里，这项权限也要车主选“始终允许”才算有。 */
    'dashcam.events': {
        params: {
            limit?: number;
            before?: string;
        };
        result: {
            events: DashcamEvent[];
        };
    };
    /** 记录仪 U 盘的情况：多大、还剩多少，每种录像有多少，最新的一段是什么时候。没有插 U 盘时 `disk` 是 null。要把整个 U 盘数一遍，第一次可能要等几秒，之后一分钟内直接用数过的结果。 */
    'dashcam.disk': {
        params: {};
        result: {
            disk: DashcamDisk | null;
        };
    };
    /** 车写在录像里的行驶数据：车速、挡位、方向盘、转向灯等，大约每 0.2 秒一个。`path` 是 `dashcam.events` 返回的视频。系统版本低于 2025.44.25 或者硬件早于 HW3 的车不写，这时 `points` 是空的。经纬度的规则和 `dashcam.events` 相同。 */
    'dashcam.telemetry': {
        params: {
            path: string;
        };
        result: {
            duration_s: number;
            frames: number;
            points: DashcamPoint[];
        };
    };
    /** 把 `dashcam.events` 返回的视频或缩略图路径换成可播放的地址。录像里自带的车速、挡位等数据原样保留；其中的经纬度同样要有 `location` 权限，没有时会换成地球上不存在的数值（大于 180），请当作没有。 */
    'dashcam.media_url': {
        params: {
            path: string;
        };
        result: {
            url: string;
        };
    };
    /** 直接读取 `dashcam.events` 返回的视频或缩略图。一次最多 8 MB，从 `offset` 开始，`size` 是整个文件的大小。经纬度的规则和 `dashcam.media_url` 相同。页面里播放请用 `dashcam.media_url`；要上传，在 `net.fetch` 的 `body_parts` 里写 `clip` 就行，不用先读出来。 */
    'dashcam.read': {
        params: {
            path: string;
            offset?: number;
            length?: number;
        };
        result: {
            base64: string;
            size: number;
        };
    };
    /** 把 `dashcam.events` 返回的视频或缩略图存一份到应用自己的文件里，`save_as` 是存到哪里。多大都行，内容不经过应用。经纬度的规则和 `dashcam.media_url` 相同。 */
    'dashcam.save': {
        params: {
            path: string;
            save_as: string;
        };
        result: {
            size: number;
        };
    };
    /** 读取保存的值，没有时为 null。 */
    'storage.get': {
        params: {
            key: string;
        };
        result: {
            value: Json;
        };
    };
    /** 保存一个值，重启和更新后仍在。每个应用一共最多 5 MB，更大的内容请用 `files.write`。 */
    'storage.set': {
        params: {
            key: string;
            value: Json;
        };
        result: {};
    };
    /** 删除一个值。 */
    'storage.delete': {
        params: {
            key: string;
        };
        result: {};
    };
    /** 列出保存过的键。 */
    'storage.list': {
        params: {
            prefix?: string;
        };
        result: {
            keys: string[];
            used_bytes: number;
            quota_bytes: number;
        };
    };
    /** 读取应用自己的文件，`size` 是整个文件的大小。一次最多 8 MB，更大的用 `offset` 和 `length` 分段读；没有写 `length`、剩下的又超过 8 MB 时返回错误，不会只给一部分。SDK 的 `files.read` 会自动分段。页面里要显示或播放，请用 `files.url`。 */
    'files.read': {
        params: {
            path: string;
            offset?: number;
            length?: number;
        };
        result: {
            base64: string;
            size: number;
        };
    };
    /** 写入文件，返回写完后有多大。`append` 为 true 时接在末尾，否则整个换掉：要么换成完整的新内容，要么保持原样。文件的大小和个数没有上限，只看车机还有多少空间，不够时返回 `quota_exceeded`。一次最多约 24 MB，更大的分几次接着写，SDK 的 `files.write` 会自动分段。放在 `cache/` 下的不进车主的备份。 */
    'files.write': {
        params: {
            path: string;
            base64: string;
            append?: boolean;
        };
        result: {
            size: number;
        };
    };
    /** 列出应用自己的文件。`free_bytes` 是现在还能存多少，null 表示不知道。`saving` 是正在保存的文件：已经有多少、一共多少（null 表示不知道）。还没存完的内容在同名加 `.part` 的文件里。 */
    'files.list': {
        params: {
            prefix?: string;
        };
        result: {
            files: {
                path: string;
                size: number;
                modified_ms: number;
            }[];
            used_bytes: number;
            free_bytes: number | null;
            saving: {
                path: string;
                have: number;
                all: number | null;
            }[];
        };
    };
    /** 把自己的文件换成可以直接放进 `<img>`、`<video>`、`<audio>` 的地址，可以拖动进度，也可以用 `fetch` 读。页面关掉后失效。 */
    'files.url': {
        params: {
            path: string;
        };
        result: {
            url: string;
        };
    };
    /** 给文件或文件夹换个名字或位置，多大都马上完成。新位置上已经有文件时会替换它。 */
    'files.move': {
        params: {
            from: string;
            to: string;
        };
        result: {};
    };
    /** 删除文件，或者连同里面的内容删除整个文件夹。本来就没有也不算出错。 */
    'files.delete': {
        params: {
            path: string;
        };
        result: {};
    };
    /** 停下正在往这个位置保存的内容，也就是写了 `save_as` 的那次调用，它会返回 `cancelled_by_owner`。真正停下后才返回，`stopped` 为 false 表示那里没有在保存。 */
    'files.stop': {
        params: {
            path: string;
        };
        result: {
            stopped: boolean;
        };
    };
    /** 生成一个临时下载链接，车主用手机扫 `qr_svg` 就能看到并保存，页面上有每个文件的校验值。`paths` 是自己的文件；`clips` 是 `dashcam.events` 里的视频和缩略图，不用先存一份，但要 `dashcam` 权限：车主收回权限后，链接里的录像就打不开了；没有 `location` 权限时，录像里的位置会去掉。手机需和车机在同一网络。链接 20 分钟内有效，要更久就写 `valid_s`，单位是秒，最长 7 天。 */
    'files.share': {
        params: {
            paths?: string[];
            clips?: string[];
            title?: string;
            valid_s?: number;
        };
        result: {
            url: string;
            path: string;
            qr_svg: string;
            expires_in_s: number;
        };
    };
    /** 把内容交给别的应用或手机，去哪里由车主在系统弹窗里选。`data` 是内容本身（最多 8 MB），或者用 `path` 交出自己的一个文件。交给手机只支持文件和网址。在手机、电脑上远程打开时，直接给出下载链接。 */
    'share.send': {
        params: {
            type: string;
            title?: string;
            data?: Json;
            path?: string;
        };
        result: {
            to: 'app' | 'phone';
        };
    };
    /** 取走车主刚交给这个应用的内容，没有时为 null。只能取一次，10 分钟内有效。能接收什么写在清单的 `accepts` 里。 */
    'share.receive': {
        params: {};
        result: {
            item: SharedItem | null;
        };
    };
    /** 向别处要一样东西，例如请车主在地图里选一个地点。`title` 是你要什么，最多 16 个字，英文字母算半个，不能有“”和【】。从哪个应用、手机还是车上来，由车主在系统弹窗里选。结果用 `share.wait` 取。只能在车机上用。 */
    'share.ask': {
        params: {
            types: string[];
            title: string;
        };
        result: {
            ask: string;
        };
    };
    /** 等 `share.ask` 的结果，最多等 25 秒，没好时 `done` 为 false，请接着再等。`item` 为 null 表示车主取消了。半小时内有效。 */
    'share.wait': {
        params: {
            ask: string;
        };
        result: {
            done: boolean;
            item: SharedItem | null;
        };
    };
    /** 把交来的文件存成应用自己的文件，`url` 是收到的内容里的 `file.url`，`save_as` 是存到哪里。多大都行，内容不经过页面。不存的话，页面关掉后就没有了。 */
    'share.save': {
        params: {
            url: string;
            save_as: string;
        };
        result: {
            size: number;
        };
    };
    /** 页面打开时调用：别的应用想要的东西，没有时为 null。能提供什么写在清单的 `gives` 里。 */
    'share.request': {
        params: {};
        result: {
            request: SharedRequest | null;
        };
    };
    /** 把 `share.request` 要的东西交回去，内容写法和 `share.send` 相同。不写 `type` 表示取消。之后系统会回到原来的应用。 */
    'share.answer': {
        params: {
            request: string;
            type?: string;
            title?: string;
            data?: Json;
            path?: string;
        };
        result: {};
    };
    /** 其他应用提供的读数，附当前数值。`value` 为 null 表示现在不知道。之后的变化看 `signals.changed`。 */
    'signals.list': {
        params: {};
        result: {
            apps: ProvidingApp[];
        };
    };
    /** 更新自己在清单 `provides.signals` 里写的读数，键是读数的 id。超过 `ttl_s` 秒（默认 300，最长 366 天）没有再更新就变成不知道。null 表示现在不知道。每个读数最多 64 KB，更大的内容请做成服务，见清单里的 `provides.service`。 */
    'signals.publish': {
        params: {
            values: Record<string, Json>;
            ttl_s?: number;
        };
        result: {};
    };
    /** 哪些应用能帮忙：它们提供的动作和服务，以及车主让不让你用。 */
    'actions.list': {
        params: {};
        result: {
            apps: HelpingApp[];
        };
    };
    /** 请另一个应用执行动作，`action` 是 `actions.list` 里的完整名字。返回的 `value` 是对方带回来的内容，没有时为 null。第一次用到哪个应用时由系统问车主，同意后它提供的都能用，不再问，在后台也能用；对方写明不用确认的不问，写明每次都要确认的每次都问。插件和原生程序第一次用、又没有人看着屏幕时返回 `permission_required`，EvuiOS 记下来，以后再问。等对方 10 秒，要更久就写 `timeout_s`，最多 3600；到时间没有回应返回 `timeout`，此时不能当作没有执行。 */
    'actions.run': {
        params: {
            action: string;
            value?: Json;
            timeout_s?: number;
        };
        result: {
            value: Json;
        };
    };
    /** 收到 `actions.run` 后，做完或做不到都要回一次。`value` 会带回给对方，什么内容都行；`message` 会显示给车主，说明为什么没做成。 */
    'actions.answer': {
        params: {
            run: string;
            ok: boolean;
            message?: string;
            value?: Json;
        };
        result: {};
    };
    /** 清单 `settings` 里各项的当前值。车主在系统设置里修改，修改后收到 `settings.changed`。 */
    'settings.get': {
        params: {};
        result: Record<string, Json>;
    };
    /** 请求清单里写明的网站，不受跨域限制。请求方式不限，没写 `method` 时，带了内容用 POST，没带用 GET。内容用 `body`（文字）、`json`（任何内容，写成 JSON 发送）、`body_base64`、`body_parts` 中的一种。局域网里的地址（例如 `http://192.168.1.20:5000`、`http://nas.local`）不用写进 `network.domains`，要申请 `network.local` 权限；那里的设备自己签发的证书也接受。会跟随跳转，每一站都按同样的规则检查，`url` 是最后回答的那个网址；`redirect` 写 `manual` 时不跟随。车机自己和车内网络的地址不能访问。写了 `wait_s`（最多 3600）时，连不上就先等着，连上了再发，适合车刚醒来、网络还没通的时候；车休眠的时间也算在里面，已经发出去的不会再发一次。网页里请用 SDK 的 `net.fetch`，它返回标准 `Response` 并支持流式读取；直接调用时一次最多返回 8 MB。
  
  别的应用提供的服务也用它访问，地址是 `http://<应用标识>.evuios/…`，见 `actions.list`。要申请 `actions` 权限，不用写进 `network.domains`；第一次用到哪个应用时由系统问车主。
  
  下载大文件：`save_as` 写存到自己的哪个文件，内容边收边存，多大都行。存完整后才换上新的，中途失败时原来的文件不变；这时 `body_base64` 是空的，`size` 是文件大小。网站回答的不是 2xx 时什么也不存，和平时一样返回。没有正文的 GET 断线后会自动接着下，几分钟都接不上才返回错误。再写上 `resume: true`，没下完的部分会留着，以后用同样的 `url` 和 `save_as` 再调用一次就接着下，EvuiOS 重新启动过也行。到哪里了看 `files.progress`，停下用 `files.stop`。页面关掉后会继续下完。同时下载很多个时，向同一台服务器最多同时 16 个，其余按先后排队。
  
  上传大文件：`body_parts` 是正文依次由哪些内容接成，可以是文字、base64、自己的文件 `file` 或录像 `clip`（要 `dashcam` 权限），后两种可以只取一段。拼表单、分段上传都用它。想知道发出去多少了，给这次请求起个名字写在 `progress` 里，听 `net.progress`。 */
    'net.fetch': {
        params: {
            url: string;
            method?: string;
            headers?: Record<string, string>;
            body?: string;
            json?: Json;
            body_base64?: string;
            body_parts?: ({
                text: string;
            } | {
                base64: string;
            } | {
                file: string;
                offset?: number;
                length?: number;
            } | {
                clip: string;
                offset?: number;
                length?: number;
            })[];
            wait_s?: number;
            redirect?: 'follow' | 'manual';
            save_as?: string;
            resume?: boolean;
            progress?: string;
        };
        result: {
            status: number;
            url: string;
            headers: Record<string, string>;
            body_base64: string;
            size?: number;
        };
    };
    /** 把网址换成可以直接放进 `<img>`、`<video>`、`<audio>` 的地址，内容由 EvuiOS 转发，可以拖动进度，播放列表（m3u8）里的相对路径也能用。页面自己只能加载 https 网站，所以 http 的图片和视频、局域网里的 NAS 和摄像头、要自己带请求头的内容都用它。需要的权限和 `net.fetch` 相同。只能看和听：返回网页或脚本时不会运行。页面关掉后失效。 */
    'net.media_url': {
        params: {
            url: string;
            headers?: Record<string, string>;
        };
        result: {
            url: string;
        };
    };
    /** 清单 `devices` 里的设备，以及车主有没有给它选定一台真实的设备。`linked` 不代表现在连得上。 */
    'devices.list': {
        params: {};
        result: {
            devices: {
                id: string;
                title: string;
                linked: boolean;
            }[];
        };
    };
    /** 请车主选定这台设备：系统在局域网里寻找并列出来，也可以手动填写地址。车主取消时按原样返回。已经选定的可以重新选。 */
    'devices.link': {
        params: {
            id: string;
        };
        result: {
            linked: boolean;
        };
    };
    /** 请求车主选定的设备，`path` 以 / 开头。只能到达这一台：它转到自己的另一个页面时会跟随，转到别处时原样返回。换了 Wi-Fi、不在家时返回 `device_away`；写了 `wait_s`（最多 3600）时，连不上就先等着，连上了再发，适合刚到家、Wi-Fi 还没连上的时候。车休眠的时间也算在里面，不会到第二天早上才发。内容的写法，以及 `save_as`、`resume` 和 `progress` 与 `net.fetch` 相同，可以把录像传到家里的 NAS，也可以从 NAS 下载。网页里请用 SDK 的 `devices.fetch`，它返回标准 `Response` 并支持流式读取。 */
    'devices.fetch': {
        params: {
            id: string;
            path: string;
            method?: string;
            headers?: Record<string, string>;
            body?: string;
            json?: Json;
            body_base64?: string;
            body_parts?: ({
                text: string;
            } | {
                base64: string;
            } | {
                file: string;
                offset?: number;
                length?: number;
            } | {
                clip: string;
                offset?: number;
                length?: number;
            })[];
            wait_s?: number;
            redirect?: 'follow' | 'manual';
            save_as?: string;
            resume?: boolean;
            progress?: string;
        };
        result: {
            status: number;
            url: string;
            headers: Record<string, string>;
            body_base64: string;
            size?: number;
        };
    };
    /** 把选定的设备上的图片、视频或摄像头画面换成可以直接放进 `<img>`、`<video>` 的地址，其他同 `net.media_url`。 */
    'devices.media_url': {
        params: {
            id: string;
            path: string;
            headers?: Record<string, string>;
        };
        result: {
            url: string;
        };
    };
    /** 和清单里写明的网站、局域网里的设备或别的应用提供的服务，保持一个 WebSocket 连接，网址以 wss:// 或 ws:// 开头，需要的权限和 `wait_s` 的用法与 `net.fetch` 相同。`socket` 是你给它起的名字，同名的旧连接会关掉。内容从 `socket.message` 来，断开时收到 `socket.closed`，要不要重连由你决定。每个应用最多同时 256 个，一条消息最大 32 MB，车休眠时会断开。网页里请用 SDK 的 `net.connect`，它返回标准的 `WebSocket`。 */
    'net.connect': {
        params: {
            socket: string;
            url: string;
            headers?: Record<string, string>;
            protocols?: string[];
            wait_s?: number;
        };
        result: {
            protocol: string | null;
        };
    };
    /** 和车主选定的设备保持连接，其他同 `net.connect`。清单里 `speaks` 为 `tcp` 的设备收发原始字节，不用写 `path`。网页里请用 SDK 的 `devices.connect`。 */
    'devices.connect': {
        params: {
            socket: string;
            id: string;
            path?: string;
            headers?: Record<string, string>;
            protocols?: string[];
            wait_s?: number;
        };
        result: {
            protocol: string | null;
        };
    };
    /** 从打开的连接发出一条文字或二进制消息。按调用的先后发送。 */
    'socket.send': {
        params: {
            socket: string;
            text?: string;
            base64?: string;
        };
        result: {};
    };
    /** 关闭连接。已经交给 `socket.send` 的会先发完，之后不再收到 `socket.closed`。 */
    'socket.close': {
        params: {
            socket: string;
        };
        result: {};
    };
    /** 在独立窗口打开清单里写明的网站。`network.domains` 写了 `*`，或者另外申请了 `network.local`，也能打开局域网里的网页，例如 NAS 和路由器。`same_page` 表示没有独立窗口可用，应用需自行跳转。 */
    'window.open_external': {
        params: {
            url: string;
        };
        result: {
            opened: boolean;
            mode: 'window' | 'same_page';
        };
    };
    /** 关闭自己打开的独立窗口。 */
    'window.close': {
        params: {};
        result: {
            closed: boolean;
        };
    };
    /** 在车机桌面添加或更新一个网页图标，每个应用最多 200 个。`driving` 可以不写。写 `park_only` 时行驶中整页遮住，写 `video_park_only` 时只遮住视频、留着声音。 */
    'shortcut.put': {
        params: {
            id: string;
            title: string;
            url: string;
            color?: string;
            driving?: 'allowed' | 'park_only' | 'video_park_only';
        };
        result: {};
    };
    /** 删除自己添加的图标。 */
    'shortcut.remove': {
        params: {
            id: string;
        };
        result: {};
    };
    /** 打开自己添加的图标，效果和车主在桌面点它相同：独立窗口，带返回按钮，登录状态会保留。读不到挡位时没有独立窗口可用，因为倒车时没法把它让开；这时返回 `same_page`，请自行跳转到 `url`。 */
    'shortcut.open': {
        params: {
            id: string;
        };
        result: {
            opened: boolean;
            mode: 'window' | 'same_page';
            url: string;
        };
    };
    /** 列出自己添加的图标。 */
    'shortcut.list': {
        params: {};
        result: {
            shortcuts: {
                id: string;
                title: string;
                url: string;
                color: string;
                driving: string;
            }[];
        };
    };
    /** 请车主把你的应用设成首页，由系统弹窗确认。清单里要写 `ui.home: true`。已经是首页时直接返回 true。车主也可以自己在设置里选。 */
    'home.request': {
        params: {};
        result: {
            home: boolean;
        };
    };
    /** 车主装了哪些应用，放了哪些网页图标。放在 EvuiOS 设置里的几页，例如自动化，不在里面。之后的变化看 `apps.changed`。 */
    'apps.list': {
        params: {};
        result: {
            apps: ListedApp[];
            shortcuts: ListedShortcut[];
        };
    };
    /** 打开一个应用，和车主在自带首页上点它一样，你的页面留在后面。没有页面的应用会打开它的设置。写了 `shortcut` 时，打开这个应用添加的那个网页图标。你的页面正被看着时才能用。 */
    'apps.open': {
        params: {
            app_id: string;
            shortcut?: string;
        };
        result: {};
    };
    /** 打开系统设置。写了 `app_id` 时直接到这个应用的那一页，权限、设置项、占用的空间和卸载都在那里。 */
    'apps.settings': {
        params: {
            app_id?: string;
        };
        result: {};
    };
    /** 请车主卸载一个应用，由系统弹窗确认，`uninstalled` 为 false 表示车主没有同意。它的数据保留 30 天，这期间装回来还在。EvuiOS 内置的应用卸载不了，不问车主，直接返回 `not_supported`。 */
    'apps.uninstall': {
        params: {
            app_id: string;
        };
        result: {
            uninstalled: boolean;
        };
    };
    /** 车主添加了哪些软件源，里面有哪些应用，不含放在 EvuiOS 设置里的几页。几个软件源都有同一个应用时各算一项。之后的变化看 `store.changed`。你的商店有自己的目录时可以不用它。 */
    'store.list': {
        params: {};
        result: {
            offers: StoreOffer[];
            sources: StoreSource[];
        };
    };
    /** 现在就到各个软件源看看有没有新内容，看完才返回，读不到的原因写在 `store.list` 的 `error` 里。平时 EvuiOS 每 12 小时自己看一次。每分钟最多 10 次。 */
    'store.refresh': {
        params: {};
        result: {};
    };
    /** 请车主添加一个软件源，由系统弹窗确认。`url` 是它的 `repo.json` 的网址。已经添加过的不再问。`added` 为 false 表示车主没有同意。 */
    'store.add_source': {
        params: {
            url: string;
        };
        result: {
            added: boolean;
            source?: StoreSource;
        };
    };
    /** 安装或更新一个应用，下载、检查和确认都由 EvuiOS 做。
  
  装软件源里的写 `app_id`，几个软件源都有它时再用 `source` 写明是哪一个。装自己目录里的，先把应用包和它的签名文件（同名加 `.sig.json`）存成自己的文件，再在 `file` 里写应用包的位置；网页里用 SDK 的 `store.installFrom` 一步做完。没有签名的包只有打开开发者模式后才能装。
  
  第一次装一个应用时，系统显示它是谁做的、要哪些权限，车主点了安装才装，`installed` 为 false 表示车主没有同意。把已经装着的更新到同一个发布者的新版本不用再确认，换成旧版本要确认，换成另一个发布者的同名应用不行。要车主确认、又没有人看着你的页面时，返回 `waiting: true`：已经下载和检查好，在 EvuiOS 的首页上等车主决定，最多等 12 小时。没有装上时返回 `install_failed`，原因可以直接显示给车主。 */
    'store.install': {
        params: {
            app_id?: string;
            source?: string;
            file?: string;
        };
        result: {
            installed: boolean;
            app_id: string;
            version: string;
            waiting?: boolean;
        };
    };
    /** 停下自己请求的下载，那次 `store.install` 会返回 `cancelled_by_owner`。`stopped` 为 false 表示没有在下载，或者不是你请求的。 */
    'store.stop': {
        params: {
            app_id: string;
        };
        result: {
            stopped: boolean;
        };
    };
    /** 显示一条系统提醒，最多 500 个字，每分钟 60 条。写了 `id` 时，同一个 `id` 的新内容会换掉旧的。`shown` 为 false 表示当前没有可以显示提醒的页面，提醒会保留到下次打开。 */
    'notify.show': {
        params: {
            id?: string;
            text: string;
            level?: 'info' | 'warning';
        };
        result: {
            id: string;
            shown: boolean;
        };
    };
    /** 收回一条提醒。 */
    'notify.clear': {
        params: {
            id: string;
        };
        result: {};
    };
    /** 在 EvuiOS 统一管理的原车顶部状态栏展示一条简短状态（最多 16 字），由平台统一跟随日夜、自动避让原车图标并在倒车或息屏时自动隐藏。车主可随时在设置里单独隐藏。应用停止或卸载时自动清除。 */
    'statusbar.set': {
        params: {
            label: string;
            detail?: string;
            tone?: 'neutral' | 'ok' | 'warning' | 'danger';
            dot?: boolean;
            priority?: number;
        };
        result: {
            visible: boolean;
        };
    };
    /** 清除自己发布在原车顶部状态栏上的状态。 */
    'statusbar.clear': {
        params: {};
        result: {};
    };
    /** 设置定时器，到时收到 `timer` 事件。`after_s` 之后来一次，`every_s` 每隔这么久来一次，两个都写时先等前者；都可以写小数，从 0.05 秒到 366 天，最多 1000 个。隔一段来一次的按时间表走，处理得慢也不会越来越晚。车休眠的时间算在内：醒来时已经过了的马上来，错过几次也只来一次。 */
    'timer.set': {
        params: {
            id: string;
            after_s?: number;
            every_s?: number;
        };
        result: {};
    };
    /** 取消定时器。 */
    'timer.cancel': {
        params: {
            id: string;
        };
        result: {};
    };
    /** 应用自己的界面、插件和原生程序之间互相发消息，发给另外两方，对方收到 `plugin.message`。自动化规则也可以用它通知应用。 */
    'plugin.send': {
        params: {
            message: Json;
        };
        result: {};
    };
    /** 接收方向盘媒体键，之后收到 `media.key`。同一时间只给最后申请的应用。 */
    'media.keys.claim': {
        params: {
            active: boolean;
        };
        result: {
            active: boolean;
        };
    };
    /** 锁车后保持唤醒这么多分钟，最多 10080（7 天），0 表示取消。第一次开启时由系统问车主，同意后不再问，取消不用问。电量降到 20% 时自动结束，这时也不能再开启。读不到电量时最多 60 分钟，实际到什么时候以返回的 `until` 为准。结束或取消后，车最多再过 20 分钟才会休眠。 */
    'power.keep_awake': {
        params: {
            minutes: number;
        };
        result: {
            until: string | null;
        };
    };
    /** 暂缓或恢复系统升级。第一次暂缓时由系统问车主，同意后不再问，恢复不用问。卸载应用会自动恢复。 */
    'system.ota_block.set': {
        params: {
            blocked: boolean;
        };
        result: {
            outcome: 'confirmed' | 'written';
        };
    };
    /** 自己的自动化规则，包括清单里的和用 `automation.put` 添加的。`text` 是系统写的完整说明，“什么时候”“如果”“就”各占一行，车主启用时看到的就是它。 */
    'automation.list': {
        params: {};
        result: {
            rules: {
                rule: Automation;
                text: string;
                enabled: boolean;
                source: 'manifest' | 'owner';
            }[];
        };
    };
    /** 添加或修改一条规则，最多 500 条。内容变化后需要重新启用。 */
    'automation.put': {
        params: {
            rule: Automation;
        };
        result: {};
    };
    /** 删除用 `automation.put` 添加的规则。 */
    'automation.remove': {
        params: {
            id: string;
        };
        result: {};
    };
    /** 启用或停用规则。启用时由系统向车主说明规则内容并确认，规则要用的权限也在这时一次问好。没有开着的屏幕时不能启用，返回 `no_display`。 */
    'automation.set_enabled': {
        params: {
            id: string;
            enabled: boolean;
        };
        result: {
            enabled: boolean;
        };
    };
    /** 让一条已经启用的规则现在就执行，不等它的触发条件，也不受 `cooldown_s` 限制。`value` 在规则里写作 `{{trigger}}`。马上返回，做得怎么样看 `automation.changed`。规则里 `if` 写的条件不满足时不执行，`started` 为 false，`reason` 写明原因。它正在执行时排在后面，轮到时再看条件。还没有启用时返回 `permission_required`。 */
    'automation.run': {
        params: {
            id: string;
            value?: Json;
        };
        result: {
            started: boolean;
            reason: string | null;
        };
    };
    /** 最近的执行记录，新的在前，最多 200 条。 */
    'automation.history': {
        params: {};
        result: {
            runs: AutomationRun[];
        };
    };
    /** 随包原生程序的状态，`status` 是它写在 `status.json` 里的内容。`waiting` 为 true 表示它要以最高权限运行，还在等车主同意。 */
    'native.status': {
        params: {};
        result: {
            running: boolean;
            waiting: boolean;
            reason: string | null;
            status: Json;
        };
    };
    /** 启动、停止或重启随包原生程序。清单里写了 `native.root`、车主还没有同意时，启动会先由系统问车主。 */
    'native.control': {
        params: {
            action: 'start' | 'stop' | 'restart';
        };
        result: {
            running: boolean;
            waiting: boolean;
            reason: string | null;
            status: Json;
        };
    };
    /** 应用对车机系统的修改现在有没有生效，见清单里的 `module`。`files` 是被替换的文件（`new` 为 false）和新增的文件、文件夹（`new` 为 true）。`busy` 为 true 表示正在启用或停用，`waiting` 为 true 表示还在等车主同意，没有生效时 `reason` 写明原因。`car_table`：EvuiOS 现在用的是不是它带的车辆对照表，没有带时为 null。 */
    'module.status': {
        params: {};
        result: {
            on: boolean;
            busy: boolean;
            waiting: boolean;
            reason: string | null;
            files: {
                path: string;
                new: boolean;
            }[];
            car_table: boolean | null;
        };
    };
    /** 启用、停用或重新启用对车机系统的修改，有了结果才返回：`module.prepare` 和 `module.start` 各最多运行 10 分钟，`module.stop` 最多 1 分钟。车主还没有同意时，启用会先由系统问车主。`restart` 先恢复原样，再从头来一遍，包括 `module.prepare`：车主在应用里换了选项、要放另一份文件时用它。`stop` 到 EvuiOS 下次启动为止，要长期停用请让车主关掉应用的后台运行。 */
    'module.control': {
        params: {
            action: 'start' | 'stop' | 'restart';
        };
        result: {
            on: boolean;
            busy: boolean;
            waiting: boolean;
            reason: string | null;
            files: {
                path: string;
                new: boolean;
            }[];
            car_table: boolean | null;
        };
    };
    /** 以最高权限（root）执行一条命令，相当于安卓上的 `su -c`。第一次由系统问车主，命令原文会给车主看；同意后不再问，车主也可以选每次都问。`command` 交给 `sh` 执行，`args` 依次是其中的 `$1`、`$2`……，来自别处的内容请放在 `args` 里，不要拼进 `command`。工作目录是应用的数据目录，环境变量 `EVUIOS_APP_DIR` 是应用包的内容，里面带执行权限的文件可以直接运行。`code` 是退出码，不为 0 不算接口出错。默认最多 60 秒，`timeout_s` 可以写到 86400（一天），到时间会结束它并返回 `timeout`。输出各保留开头 4 MB，超过时 `truncated` 为 true，更多的内容请写进文件，再用 `files.read` 读。EvuiOS 的其他权限和提醒管不住这条命令，它改过的东西也不会因为收回权限而还原。 */
    'root.run': {
        params: {
            command: string;
            args?: string[];
            stdin?: string;
            timeout_s?: number;
        };
        result: {
            code: number;
            stdout: string;
            stderr: string;
            truncated: boolean;
        };
    };
}
export interface Events {
    /** 车辆状态变化，最多每秒 4 次。连接后先收到一次当前状态。 */
    'vehicle.state.changed': VehicleState;
    /** 可用功能变化，例如与车辆断开连接。 */
    'vehicle.availability.changed': Record<string, {
        available: boolean;
        reason?: FeatureReason;
    }>;
    /** 车主修改了授权，或者回答了后台的请求。附每项权限现在的授权情况。车主改了让不让你用某个应用时也会发，这时重新调用 `actions.list` 看结果。 */
    'permission.changed': Record<string, Grant>;
    /** 车主修改了设置，附全部设置值。 */
    'settings.changed': Record<string, Json>;
    /** 主题或日夜模式变化。SDK 会自动更新样式。 */
    'theme.changed': {
        light: boolean;
    };
    /** 方向盘按键，需先调用 `media.keys.claim`。 */
    'media.key': {
        key: 'next' | 'prev' | 'play_pause';
    };
    /** 应用自己的另一部分用 `plugin.send` 发来的消息，`from` 是谁发的：界面、插件、原生程序，或者一条自动化规则。 */
    'plugin.message': {
        message: Json;
        from: 'page' | 'plugin' | 'program' | 'rule';
    };
    /** 插件打开的连接收到一条消息，文字或二进制。只有插件能收到，不用写进 `plugin.events`。 */
    'socket.message': {
        socket: string;
        text: string;
    } | {
        socket: string;
        base64: string;
    };
    /** 插件打开的连接断了。`code` 是对方给的，或者 4900 连接断了、4901 应用切到后台、4902 车要休眠、4903 不再允许。车醒来后收到 `app.resume`，可以那时重连。 */
    'socket.closed': {
        socket: string;
        code: number;
        reason: string;
    };
    /** 其他应用的读数变了，键是完整名字，只包含变化的。 */
    'signals.changed': {
        values: Record<string, Json>;
    };
    /** 到了或离开了车主起过名字的地方。 */
    'places.changed': {
        places: NamedPlace[];
    };
    /** 记录仪 U 盘有了变化：插上、拔掉、有新的事件或新的一段录像，看 `what`。EvuiOS 每 15 秒看一次，没有应用在听就不看。新事件等车把截图写完再告诉你，最多等一分钟。收到 `connected` 时请用 `dashcam.events` 自己对一遍：EvuiOS 没在看的时候发生的，只能这样知道。这里不带地点，需要时用 `dashcam.events` 取。插件要收到它，把它写进 `plugin.events`。 */
    'dashcam.changed': DashcamChange;
    /** 有应用或自动化请你执行 `provides.actions` 里的动作，需要确认的已经由系统问过车主。`from` 是请你帮忙的应用的标识。请用 `actions.answer` 回复，对方只等 `answer_within_s` 秒，一般是 10 秒。 */
    'actions.run': {
        run: string;
        action: string;
        value: Json;
        from: string;
        answer_within_s: number;
    };
    /** 正在保存的文件到哪里了，大约每半秒一次，结束时再发一次。`path` 是调用时写的 `save_as`，`all` 是一共多大，null 表示不知道。 */
    'files.progress': {
        path: string;
        have: number;
        all: number | null;
        state: 'saving' | 'saved' | 'failed';
    };
    /** 正在发送的正文出去多少字节了，大约每半秒一次，发完时再发一次。`id` 是调用时写的 `progress`，`all` 是一共多少。跟随跳转、换个地址重新发送时从头算起。 */
    'net.progress': {
        id: string;
        sent: number;
        all: number;
    };
    /** 装了、更新了或者卸载了应用，网页图标变了，或者有应用开始、停止放声音。请重新调用 `apps.list`。 */
    'apps.changed': {};
    /** 软件源有了新内容，或者装着的应用变了。请重新调用 `store.list`。 */
    'store.changed': {};
    /** 自己请求的下载到哪里了，大约每半秒一次，单位是字节。`checking` 表示下载完了，正在检查，`over` 表示这次下载结束了，装没装上看 `store.install` 的返回。 */
    'store.progress': {
        app_id: string;
        have: number;
        all: number;
        state: 'downloading' | 'checking' | 'over';
    };
    /** 自己的一条规则开始执行了，或者执行完了：各发一次，看 `ok`。 */
    'automation.changed': AutomationRun;
    /** 车主选定、更换或断开了一台设备。 */
    'devices.changed': {
        devices: {
            id: string;
            title: string;
            linked: boolean;
        }[];
    };
    /** 进入或离开全屏。只有页面能收到。 */
    'screen.changed': {
        full: boolean;
    };
    /** 连接断开得太久，中间有些事件补不回来了。设置、设备、授权和车辆状态会自动重新发一次，其他关心的内容请重新读取。 */
    'events.missed': {};
    /** 应用即将被遮住或暂停，请保存数据并停止播放。 */
    'app.suspend': {
        reason: string;
    };
    /** 屏幕重新打开，或者车醒来了。断开的连接这时可以重连，放旧了的内容可以重新读。 */
    'app.resume': {};
    /** 应用已更新，SDK 会自动重新加载页面。 */
    'app.reload': {};
}
