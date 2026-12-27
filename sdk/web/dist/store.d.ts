import { type DownloadOptions, type SaveOptions } from './files';
export declare function install(app_id: string, { source, onProgress }?: {
    source?: string;
} & Pick<SaveOptions, 'onProgress'>): Promise<{
    installed: boolean;
    app_id: string;
    version: string;
    waiting?: boolean;
}>;
export type InstallOptions = Pick<DownloadOptions, 'headers' | 'onProgress' | 'signal'> & {
    /** 签名文件的网址，不写就是应用包的网址加上 `.sig.json`。 */
    signature?: string | URL;
};
export declare function installFrom(url: string | URL, { signature, ...options }?: InstallOptions): Promise<{
    installed: boolean;
    app_id: string;
    version: string;
    waiting?: boolean;
}>;
