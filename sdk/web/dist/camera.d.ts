import type { Camera } from './api.gen';
import { EvuiError } from './client';
export interface LiveView {
    stop(): void;
}
export interface AttachOptions {
    /** 每次状态变化时调用。`waiting` 附原因，SDK 会继续重试。 */
    onState?: (state: 'live' | 'waiting' | 'stopped', error?: EvuiError) => void;
}
/** 把实时画面画到 `<canvas>` 上，断开后自动重连，直到调用 `stop()`。画面停住时会清空，不留下过时的画面。 */
export declare function attach(canvas: HTMLCanvasElement, camera: Camera, o?: AttachOptions): LiveView;
/** 和 `attach` 一样，放的是应用自带程序送出的视频，格式要和 `camera.live.open` 的相同。画面没有变化时，每秒也要送一帧。 */
export declare function play(canvas: HTMLCanvasElement, url: string, o?: AttachOptions): LiveView;
/** 取一张实时画面。 */
export declare function snapshot(camera: Camera, type?: 'image/jpeg' | 'image/png'): Promise<Blob>;
export declare const canDecode: () => boolean;
type Layout = 'pillars' | 'four' | 'six';
type GridState = (camera: Camera, state: 'live' | 'waiting' | 'stopped', error?: EvuiError) => void;
/** 多个镜头共用一个连接。双 B 柱预览只包含车机裁剪后的两侧，分到各自的画布上。 */
export declare function grid(layout: Layout, canvases: Partial<Record<Camera, HTMLCanvasElement>>, onState: GridState): LiveView;
export {};
