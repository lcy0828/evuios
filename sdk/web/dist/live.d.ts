import { EvuiError } from './client';
/** `wait_s`：连不上时最多等几秒。 */
export interface ConnectOptions {
    protocols?: string | string[];
    headers?: Record<string, string>;
    wait_s?: number;
}
/** 标准的 `WebSocket`，多一个 `failure`：没连上时说明原因。 */
export declare class LiveSocket extends WebSocket {
    failure: EvuiError | null;
    constructor(to: object, protocols?: string | string[]);
}
/**
 * 保持连接：断了就隔一会儿重连，回到前台、授权或设备变化时马上重连。
 * `open` 打开一个连接，`use` 每次连接都会调用，在里面设置 `onopen`、`onmessage`。返回停止的函数。
 */
export declare function keepOpen(open: () => WebSocket, use: (socket: WebSocket) => void): () => void;
