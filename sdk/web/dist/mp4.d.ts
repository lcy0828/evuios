/**
 * 没有 `VideoDecoder` 时用：手机从普通的 http 网址打开就是这样。浏览器自带的播放器只收 MP4，
 * 所以把每一帧都包成一小段 MP4 交给它，不等下一帧。
 */
type Bytes = Uint8Array<ArrayBuffer>;
/** 带起始码的一帧 H.264，`at` 是毫秒。 */
export interface Frame {
    key: boolean;
    at: number;
    data: Bytes;
}
/** 画面出来时调用，`image` 可以直接画到 `<canvas>` 上，只在这次调用里有效。 */
export type Show = (image: CanvasImageSource, width: number, height: number) => void;
export interface Decoder {
    push(f: Frame): void;
    /** 有了它就不会再有画面，要从头来。 */
    readonly failed: Error | undefined;
    /** 在等什么，写给人看的。 */
    readonly held?: string | undefined;
    close(): void;
}
export declare const canPlayMp4: boolean;
export declare function throughMediaSource(codec: string, show: Show): Decoder;
export {};
