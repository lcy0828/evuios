import type { ErrorCode, Events, Methods } from './api.gen';
/** EvuiOS 在页面最前面写入的启动信息。 */
export interface Boot {
    session: string;
    app_id: string;
    version: string;
    driving: 'allowed' | 'park_only' | 'video_park_only';
    video_lock: boolean;
    media_keys: boolean;
    own_origin: boolean;
    in_car: boolean;
    light: boolean;
    home: string;
    base: string;
}
declare global {
    interface Window {
        __EVUIOS__?: Boot;
    }
}
export declare const boot: Boot | undefined;
export declare class EvuiError extends Error {
    readonly code: ErrorCode;
    readonly retryable: boolean;
    constructor(code: ErrorCode, message: string, retryable?: boolean);
}
export declare const outside: () => EvuiError;
/** 给外壳发消息。外壳是唯一可能的父页面，由服务端的 frame-ancestors 保证。 */
export declare function tellShell(type: string, more?: object): void;
export declare const fromShell: (e: MessageEvent) => boolean;
/** 请外壳重新加载本页，外壳会限制次数。 */
export declare function reload(reason: string): void;
export declare function failure(r: Response): Promise<EvuiError>;
export declare function call<M extends keyof Methods>(method: M, ...[params]: {} extends Methods[M]['params'] ? [params?: Methods[M]['params']] : [params: Methods[M]['params']]): Promise<Methods[M]['result']>;
type Listener<E extends keyof Events> = (data: Events[E]) => void;
/** 订阅事件，返回取消订阅的函数。车辆状态会立即收到最近一次的值。 */
export declare function on<E extends keyof Events>(event: E, fn: Listener<E>): () => void;
/** 应用自己有没有在听，不算 SDK 的那一个。 */
export declare const appListens: (event: string) => boolean;
export declare function emit(name: string, data: unknown): void;
export declare function connect(): void;
/** 和浏览器的 `fetch` 一样，多几项。 */
export type FetchInit = RequestInit & {
    /** 连不上时最多等几秒，连上了再发，适合车刚醒来、网络还没通的时候。最多 3600，车休眠的时间也算。 */
    wait_s?: number;
    /** 正文依次由哪些内容接成。里面自己的文件和录像多大都行，不经过页面。拼表单用 `evuios.net.form`。 */
    bodyParts?: Methods['net.fetch']['params']['body_parts'];
    /** 大约每半秒说一次正文已经发出去多少字节、一共多少。 */
    onProgress?: (sent: number, all: number) => void;
};
/**
 * 请求清单 `network.domains` 里的网站，或局域网里的地址（要 `network.local` 权限），不受跨域限制。用法与浏览器的 `fetch` 相同，支持流式读取。
 * 对方要求记住的 cookie 在响应头 `x-set-cookie` 里，下次带不带由应用决定。
 */
export declare const netFetch: (input: string | URL, init?: FetchInit) => Promise<Response>;
/** 请求车主选定的一台设备，`path` 以 / 开头。刚到家、Wi-Fi 可能还没连上时写 `wait_s`。用法与浏览器的 `fetch` 相同，支持流式读取。 */
export declare const deviceFetch: (id: string, path: string, init?: FetchInit) => Promise<Response>;
/** 要发什么，按 EvuiOS 的写法。 */
export declare function describe({ bodyParts, wait_s, ...init }: FetchInit): Promise<{
    head: {
        redirect?: "manual" | undefined;
        wait_s?: number | undefined;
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
        })[] | undefined;
        method: string;
        headers: {
            [k: string]: string;
        };
    };
    body: ArrayBuffer | undefined;
}>;
export declare function toBase64(b: Uint8Array): string;
export declare function fromBase64(s: string): Uint8Array<ArrayBuffer>;
export {};
