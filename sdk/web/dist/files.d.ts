import type { Methods } from './api.gen';
export declare const fileUrl: (path: string) => Promise<string>;
export declare function readFile(path: string, offset?: number, length?: number): Promise<Uint8Array<ArrayBuffer>>;
export declare function writeFile(path: string, data: string | Blob | ArrayBuffer | Uint8Array<ArrayBuffer>, append?: boolean): Promise<number>;
export interface SaveOptions {
    /** 大约每半秒说一次已经有多少字节。`all` 是一共多少，不知道时为 null。 */
    onProgress?: (have: number, all: number | null) => void;
    /** 中止后真正停下，原来的文件不变。 */
    signal?: AbortSignal | null;
}
export declare const saveClip: (path: string, saveAs: string, options?: SaveOptions) => Promise<number>;
export declare const saveShared: (item: {
    file: {
        url: string;
    } | null;
}, saveAs: string, options?: SaveOptions) => Promise<number>;
/** 正文里的一段。自己的文件 `file` 和录像 `clip` 多大都行，不经过页面，可以只取一部分。 */
export type BodyPart = NonNullable<Methods['net.fetch']['params']['body_parts']>[number];
export interface DownloadOptions extends SaveOptions, Pick<RequestInit, 'method' | 'headers' | 'body'> {
    bodyParts?: BodyPart[];
    /** 连不上时最多等几秒再开始。 */
    wait_s?: number;
    /** 没下完就停下时，留着已经下好的部分。以后再下同样的网址、存到同样的地方时接着来，EvuiOS 重新启动过也行。 */
    resume?: boolean;
}
export interface Downloaded {
    size: number;
    url: string;
    headers: Headers;
}
export declare const netDownload: (url: string | URL, saveAs: string, options?: DownloadOptions) => Promise<Downloaded>;
export declare const deviceDownload: (id: string, path: string, saveAs: string, options?: DownloadOptions) => Promise<Downloaded>;
/** 表单里的一个文件：自己的文件或录像。`name` 是告诉对方的文件名，不写就用原来的。 */
export type FormFile = Extract<BodyPart, {
    file: string;
} | {
    clip: string;
}> & {
    name?: string;
    type?: string;
};
export declare function form(fields: Record<string, string | FormFile>): {
    headers: {
        'Content-Type': string;
    };
    bodyParts: BodyPart[];
};
