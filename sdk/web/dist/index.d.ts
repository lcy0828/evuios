import type { Automation, AutomationRun, BodyAction, Cap, DashcamChange, DashcamEvent, Events, HelpingApp, Json, NamedPlace, ProvidingApp, RawSignalDiff, RawSignalItem, RawSignalReading, RawSignalRisk, SharedItem, SharedRequest, SignalReading, VehicleCategory, VehicleCategoryInfo, VehicleSignalInfo, VehicleState } from './api.gen';
import { attach, grid, play, snapshot } from './camera';
import { call, EvuiError, on } from './client';
import { form, readFile, writeFile } from './files';
import { type ConnectOptions, keepOpen, LiveSocket } from './live';
import { fill } from './screen';
import { install, installFrom } from './store';
export * from './api.gen';
export { EvuiError } from './client';
export type { FetchInit } from './client';
export type { AttachOptions, LiveView } from './camera';
export type { BodyPart, Downloaded, DownloadOptions, FormFile, SaveOptions } from './files';
export type { ConnectOptions, LiveSocket } from './live';
export type { InstallOptions } from './store';
declare function openExternal(url: string): Promise<{
    opened: boolean;
    mode: "window" | "same_page";
}>;
declare function create(): {
    /** 当前应用和运行环境。 */
    app: {
        id: string;
        version: string;
        inCar: boolean;
        base: string;
    };
    /** 调用任意接口，参数和返回值都有类型。 */
    call: typeof call;
    on: typeof on;
    EvuiError: typeof EvuiError;
    /** 回到 EvuiOS 首页。 */
    exit: () => void;
    screen: {
        /** 收起顶栏，用上整块屏幕。返回实际结果：应用没有显示在屏幕上时为 false。车主点屏幕顶部能叫回顶栏。 */
        fill: typeof fill;
        readonly full: boolean;
        onChange: (fn: (full: boolean) => void) => () => void;
    };
    permissions: {
        status: () => Promise<Record<string, import("./api.gen").Grant>>;
        /** `background`：插件在页面关闭后还要用，申请“始终允许”。 */
        request: (cap: Cap, background?: boolean) => Promise<"ask" | "while_using" | "always" | "every_time" | "fuzzy" | "deny">;
    };
    vehicle: {
        state: () => Promise<VehicleState>;
        onChange: (fn: (s: VehicleState) => void) => () => void;
        /** 12 类中文车况目录、单位、时效和所需权限。不需要权限。 */
        catalog: () => Promise<{
            categories: VehicleCategoryInfo[];
            signals: VehicleSignalInfo[];
        }>;
        /** 按分类或字段名读取扩展车况读数。 */
        signals: (opts?: {
            category?: VehicleCategory;
            ids?: string[];
        }) => Promise<Record<string, SignalReading>>;
        /** 全量 6000+ 原始车况变量（需 `vehicle.raw.read` / `vehicle.raw.write` 权限）。 */
        raw: {
            index: (opts?: {
                query?: string;
                service?: string;
                prefix?: string;
                value_contains?: string;
                refresh?: boolean;
                offset?: number;
                limit?: number;
            }) => Promise<{
                total: number;
                offset: number;
                limit: number;
                services: string[];
                prefixes: string[];
                dict_entries: number;
                items: RawSignalItem[];
            }>;
            read: (names: string[], reveal_secrets?: boolean) => Promise<Record<string, RawSignalReading>>;
            diff: (opts: {
                action: "start" | "compare" | "clear";
                snapshot_id?: string;
                names?: string[];
                prefix?: string;
                service?: string;
            }) => Promise<{
                snapshot_id: string;
                count: number;
                changed: RawSignalDiff[];
            }>;
            write: (name: string, value: string) => Promise<{
                outcome: "confirmed" | "written";
                prev: string | null;
                now: string | null;
                ledger_tracked: boolean;
                risk: RawSignalRisk;
            }>;
        };
        features: () => Promise<Record<string, {
            available: boolean;
            reason?: import("./api.gen").FeatureReason;
        }>>;
        command: (action: BodyAction) => Promise<{
            outcome: "confirmed" | "written";
        }>;
        location: () => Promise<{
            latitude: number;
            longitude: number;
            fuzzy: boolean;
            age_ms: number;
        }>;
    };
    camera: {
        attach: typeof attach;
        grid: typeof grid;
        play: typeof play;
        snapshot: typeof snapshot;
    };
    dashcam: {
        /** U 盘里的事件，新的在前。一直在录的最近录像也在里面，`kind` 为 `recent`，一天算一个。没有插 U 盘时抛出 `vehicle_offline`，不是空的。 */
        events: (limit?: number, before?: string) => Promise<DashcamEvent[]>;
        /** U 盘还剩多少、每种录像有多少。没有插 U 盘时为 null。 */
        disk: () => Promise<import("./api.gen").DashcamDisk | null>;
        /** 插上或拔掉 U 盘、有新的事件或新的一段录像。 */
        onChange: (fn: (e: DashcamChange) => void) => () => void;
        /** 车写在一段视频里的车速、挡位、方向盘等。 */
        telemetry: (path: string) => Promise<{
            duration_s: number;
            frames: number;
            points: import("./api.gen").DashcamPoint[];
        }>;
        mediaUrl: (path: string) => Promise<string>;
        /** 直接读出视频或缩略图的内容，一次最多 8 MB，`size` 是整个文件的大小。播放用 `mediaUrl`，上传用 `net.form` 或 `bodyParts`，都不用先读出来。 */
        read: (path: string, offset?: number, length?: number) => Promise<{
            data: Uint8Array<ArrayBuffer>;
            size: number;
        }>;
        /** 存一份到自己的文件 `saveAs`，多大都行，返回文件大小。 */
        save: (path: string, saveAs: string, options?: import("./files").SaveOptions) => Promise<number>;
    };
    storage: {
        get: <T extends Json>(key: string) => Promise<T | null>;
        set: (key: string, value: Json) => Promise<void>;
        delete: (key: string) => Promise<void>;
        list: (prefix?: string) => Promise<{
            keys: string[];
            used_bytes: number;
            quota_bytes: number;
        }>;
    };
    /** 自己的文件。多大、多少个都行，只看车机还有多少空间；放在 `cache/` 下的不进车主的备份。 */
    files: {
        /** 读出整个文件，或者从 `offset` 开始的 `length` 个字节。要显示或播放请用 `url`，不用读出来。 */
        read: typeof readFile;
        /** 写入文件，返回写完后的大小。`append` 为 true 时接在末尾，否则写完整了才换上新的。 */
        write: typeof writeFile;
        /** 有哪些文件，用了多少，还能存多少，哪些正在保存。 */
        list: (prefix?: string) => Promise<{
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
        }>;
        /** 换成可以直接放进 `<img>`、`<video>`、`<audio>` 的地址，也可以用 `fetch` 边读边处理。页面关掉后失效。 */
        url: (path: string) => Promise<string>;
        /** 给文件或文件夹换个名字或位置，多大都马上完成。已经有同名文件时替换它。 */
        move: (from: string, to: string) => Promise<void>;
        /** 删除文件或整个文件夹。 */
        delete: (path: string) => Promise<void>;
        /** 正在保存的内容到哪里了，插件和别的页面发起的也在里面。只想看自己发起的，用那次调用的 `onProgress`。 */
        onProgress: (fn: (e: Events["files.progress"]) => void) => () => void;
        /** 停下正在往这里保存的内容。返回那里是不是正在保存。 */
        stop: (path: string) => Promise<boolean>;
        /** 生成二维码，车主用手机扫码下载。记录仪的录像不用先存一份，写成 `{ paths, clips }`。链接 20 分钟内有效，要更久就写 `valid_s`（秒），最长 7 天。 */
        share: (what: string[] | {
            paths?: string[];
            clips?: string[];
        }, title?: string, valid_s?: number) => Promise<{
            url: string;
            path: string;
            qr_svg: string;
            expires_in_s: number;
        }>;
    };
    signals: {
        /** 其他应用提供的读数，附当前数值。 */
        list: () => Promise<ProvidingApp[]>;
        onChange: (fn: (values: Record<string, Json>) => void) => () => void;
        /** 更新自己在 `provides.signals` 里写的读数。 */
        publish: (values: Record<string, Json>, ttl_s?: number) => Promise<void>;
    };
    /** 应用之间互相帮忙。第一次用到哪个应用时由系统问车主，同意后它提供的都能用。 */
    actions: {
        /** 哪些应用能帮忙：它们能做的事，和可以直接访问的服务。服务用 `net.fetch`、`net.connect` 访问，地址是 `service.url` 加上它约定的路径。 */
        list: () => Promise<HelpingApp[]>;
        /** 请别的应用做一件事，返回它带回来的内容，没有时为 null。等对方 10 秒，要更久就写 `timeout_s`，最多 3600。 */
        run: <T extends Json>(action: string, value?: Json, timeout_s?: number) => Promise<T | null>;
        /** 执行自己在 `provides.actions` 里写的动作，返回的内容会带回给对方，抛出的错误会告诉车主。`from` 是请你帮忙的应用。页面关着时收不到，需要随时可用请写在插件里。 */
        onRun: (fn: (action: string, value: Json, from: string) => unknown) => () => void;
    };
    share: {
        /** 交给别的应用或手机，由车主在系统弹窗里选。车主取消时抛出 `cancelled_by_owner`。 */
        send: (what: {
            type: string;
            title?: string;
            data?: Json;
            path?: string;
        }) => Promise<"app" | "phone">;
        /** 页面打开时调用：取走车主刚交过来的内容，没有时为 null。文件用 `fetch(item.file.url)` 读取，要留着就用 `share.save` 存一份。 */
        receive: () => Promise<SharedItem | null>;
        /** 把交来的文件存到自己的文件 `saveAs`，多大都行，返回文件大小。不存的话，页面关掉后就没有了。 */
        save: (item: {
            file: {
                url: string;
            } | null;
        }, saveAs: string, options?: import("./files").SaveOptions) => Promise<number>;
        /** 要一样东西，例如 `{ types: ['evuios/place'], title: '收货地点' }`。从哪里来由车主选，拿到后自动回到这里。车主取消时抛出 `cancelled_by_owner`。 */
        ask: (what: {
            types: string[];
            title: string;
        }) => Promise<SharedItem>;
        /** 页面打开时调用：别的应用在等你提供什么，没有时为 null。交回后系统会关掉这个页面，回到对方那里。 */
        request: () => Promise<(SharedRequest & {
            answer(what: {
                type: string;
                title?: string;
                data?: Json;
                path?: string;
            }): Promise<void>;
            cancel(): Promise<void>;
        }) | null>;
    };
    /** 车主起过名字的地方，例如家和公司。只知道在不在，不知道在哪里。 */
    places: {
        list: () => Promise<NamedPlace[]>;
        onChange: (fn: (places: NamedPlace[]) => void) => () => void;
    };
    /** 自己的自动化规则：清单里写的，和在这里保存的。页面关着、屏幕关着时也会执行。 */
    automation: {
        /** `text` 是系统写的说明，车主启用时看到的就是它。 */
        list: () => Promise<{
            rule: Automation;
            text: string;
            enabled: boolean;
            source: "manifest" | "owner";
        }[]>;
        /** 保存一条规则，`id` 相同的会换掉，内容变了要重新启用。写得不对时，抛出的错误说明是哪里。 */
        save: (rule: Automation) => Promise<void>;
        remove: (id: string) => Promise<void>;
        /** 启用时由系统说明规则内容、请车主同意，要用的权限也一次问好。车主取消时抛出 `cancelled_by_owner`。 */
        enable: (id: string, enabled?: boolean) => Promise<boolean>;
        /** 现在就执行一次，不等触发。`value` 在规则里写作 `{{trigger}}`。没有开始时 `reason` 说明原因，做得怎么样看 `onChange`。 */
        run: (id: string, value?: Json) => Promise<{
            started: boolean;
            reason: string | null;
        }>;
        /** 最近的执行记录，新的在前。 */
        history: () => Promise<AutomationRun[]>;
        /** 一条规则开始执行（`ok` 为 null），或者执行完了。 */
        onChange: (fn: (run: AutomationRun) => void) => () => void;
    };
    settings: {
        get: () => Promise<Record<string, Json>>;
        onChange: (fn: (all: Record<string, Json>) => void) => () => void;
    };
    net: {
        /** @uses net.fetch */
        fetch: (input: string | URL, init?: import("./client").FetchInit) => Promise<Response>;
        /**
         * 下载并存到自己的文件 `saveAs`，多大都行，不经过页面。断线会自动接着下；存完整了才换上新的。网站回答的不是 2xx 时抛出错误，什么也不存。
         * @uses net.fetch
         */
        download: (url: string | URL, saveAs: string, options?: import("./files").DownloadOptions) => Promise<import("./files").Downloaded>;
        /**
         * 拼一个带文件的表单，展开后写进 `net.fetch` 或 `devices.fetch`：
         * `evuios.net.fetch(url, { method: 'POST', ...evuios.net.form({ title: '你好', video: { clip: clip.path } }) })`
         */
        form: typeof form;
        /** 换成可以直接放进 `<img>`、`<video>`、`<audio>` 的地址，由 EvuiOS 转发：http 网站、局域网里的 NAS 和摄像头、要自己带请求头的内容都可以。页面关掉后失效。 */
        mediaUrl: (url: string | URL, more?: {
            headers?: Record<string, string>;
        }) => Promise<string>;
        /**
         * 和清单里写明的网站，或局域网里的设备保持连接，网址以 wss:// 或 ws:// 开头。返回标准的 `WebSocket`，但没有跨域限制，还可以带 `headers`。
         * @uses net.fetch
         */
        connect: (url: string | URL, { protocols, ...more }?: ConnectOptions) => LiveSocket;
    };
    keepOpen: typeof keepOpen;
    /** 清单 `devices` 里的设备，例如家里的灯。连接哪一台由车主决定，应用不知道地址。 */
    devices: {
        list: () => Promise<{
            id: string;
            title: string;
            linked: boolean;
        }[]>;
        /** 请车主选定一台。返回最后有没有选定。 */
        link: (id: string) => Promise<boolean>;
        /** @uses devices.fetch */
        fetch: (id: string, path: string, init?: import("./client").FetchInit) => Promise<Response>;
        /**
         * 从选定的设备下载，存到自己的文件 `saveAs`。用法和 `net.download` 一样。
         * @uses devices.fetch
         */
        download: (id: string, path: string, saveAs: string, options?: import("./files").DownloadOptions) => Promise<import("./files").Downloaded>;
        /** 换成可以直接放进 `<img>`、`<video>` 的地址，例如摄像头的画面。页面关掉后失效。 */
        mediaUrl: (id: string, path: string, more?: {
            headers?: Record<string, string>;
        }) => Promise<string>;
        /**
         * 和选定的设备保持连接，返回标准的 `WebSocket`。清单里 `speaks` 为 `tcp` 的设备收发原始字节，不用写 `path`。
         * @uses devices.fetch
         */
        connect: (id: string, path?: string, { protocols, ...more }?: ConnectOptions) => LiveSocket;
        onChange: (fn: (devices: {
            id: string;
            title: string;
            linked: boolean;
        }[]) => void) => () => void;
    };
    notify: (text: string, level?: "info" | "warning", id?: string) => Promise<{
        id: string;
        shown: boolean;
    }>;
    /** 统一的原车顶部状态栏（由 EvuiOS 统一排版、跟随日夜和倒车隐藏）。 */
    statusbar: {
        set: (item: {
            label: string;
            detail?: string;
            tone?: "neutral" | "ok" | "warning" | "danger";
            dot?: boolean;
            priority?: number;
        }) => Promise<{
            visible: boolean;
        }>;
        clear: () => Promise<void>;
    };
    /** 和应用自己在后台的部分通信：插件，还有随包的原生程序。 */
    plugin: {
        send: (message: Json) => Promise<void>;
        /** `from` 是谁发的：`'plugin'`、`'program'`（原生程序）或 `'rule'`（自己的自动化规则）。 */
        onMessage: (fn: (message: Json, from: Events["plugin.message"]["from"]) => void) => () => void;
    };
    /** 随包的原生程序。 */
    native: {
        status: () => Promise<{
            running: boolean;
            waiting: boolean;
            reason: string | null;
            status: Json;
        }>;
        control: (action: "start" | "stop" | "restart") => Promise<{
            running: boolean;
            waiting: boolean;
            reason: string | null;
            status: Json;
        }>;
    };
    /** 清单里 `module` 写的、对车机系统的修改。 */
    module: {
        status: () => Promise<{
            on: boolean;
            busy: boolean;
            waiting: boolean;
            reason: string | null;
            files: {
                path: string;
                new: boolean;
            }[];
            car_table: boolean | null;
        }>;
        /** 有了结果才返回。停用后系统文件恢复原样，`restart` 会连同 `module.prepare` 从头再来一遍。 */
        control: (action: "start" | "stop" | "restart") => Promise<{
            on: boolean;
            busy: boolean;
            waiting: boolean;
            reason: string | null;
            files: {
                path: string;
                new: boolean;
            }[];
            car_table: boolean | null;
        }>;
    };
    root: {
        /**
         * 以最高权限执行一条命令，写法和终端里一样，例如 `root.run('cat "$1"', ['/proc/uptime'])`。
         * 来自别处的内容请放在 `args` 里，不要拼进命令。命令没有成功不会抛出错误，请看返回的 `code`。
         */
        run: (command: string, args?: string[], more?: {
            stdin?: string;
            timeout_s?: number;
        }) => Promise<{
            code: number;
            stdout: string;
            stderr: string;
            truncated: boolean;
        }>;
    };
    /** 车主装的应用，做首页时用，要 `apps` 权限。 */
    apps: {
        /** 装了哪些应用，放了哪些网页图标。 */
        list: () => Promise<{
            apps: import("./api.gen").ListedApp[];
            shortcuts: import("./api.gen").ListedShortcut[];
        }>;
        /** 打开一个应用，和车主在自带首页上点它一样。写了 `shortcut` 时，打开它添加的那个网页图标。 */
        open: (app_id: string, shortcut?: string) => Promise<void>;
        /** 打开系统设置，写了 `app_id` 时直接到这个应用的那一页。 */
        settings: (app_id?: string) => Promise<void>;
        /** 请车主卸载一个应用。车主没有同意时返回 false。 */
        uninstall: (app_id: string) => Promise<boolean>;
        /** 装了、更新了、卸载了应用，网页图标变了，或者有应用开始、停止放声音。请重新调用 `list`。 */
        onChange: (fn: () => void) => () => void;
    };
    home: {
        /** 请车主把自己设成首页，返回最后是不是首页。现在是不是，看 `system.info` 的 `home`。 */
        request: () => Promise<boolean>;
    };
    /** 安装别的应用，做商店时用，要 `install` 权限。 */
    store: {
        /** 车主添加的软件源里有哪些应用。商店有自己的目录时可以不用它。 */
        list: () => Promise<{
            offers: import("./api.gen").StoreOffer[];
            sources: import("./api.gen").StoreSource[];
        }>;
        /** 现在就到各个软件源看看有没有新内容。 */
        refresh: () => Promise<void>;
        /** 请车主添加一个软件源。车主没有同意时返回 null。 */
        addSource: (url: string) => Promise<import("./api.gen").StoreSource | null>;
        /** 安装或更新软件源里的一个应用。几个软件源都有它时用 `source` 写明是哪一个。 */
        install: typeof install;
        /** 停下 `install` 正在下载的内容，那次调用会抛出 `cancelled_by_owner`。 */
        stop: (app_id: string) => Promise<boolean>;
        /**
         * 安装自己目录里的：从这个网址下载应用包和它的签名，再交给 EvuiOS。网站要写在 `network.domains` 里。
         * @uses net.fetch
         */
        installFrom: typeof installFrom;
        /** 安装已经存成自己文件的应用包，签名放在旁边，同名加 `.sig.json`。 */
        installFile: (path: string) => Promise<{
            installed: boolean;
            app_id: string;
            version: string;
            waiting?: boolean;
        }>;
        /** 软件源或者装着的应用变了。请重新调用 `list`。 */
        onChange: (fn: () => void) => () => void;
    };
    /** 打开清单里写明的网站。没有独立窗口可用时在当前页打开。页面里普通的链接和 `window.open` 也会这样打开。 */
    openExternal: typeof openExternal;
};
export type Evuios = ReturnType<typeof create>;
/** 页面里只会有一份：EvuiOS 已经自动加载了 SDK，打包进应用的副本直接使用它。 */
export declare const evuios: Evuios;
export default evuios;
