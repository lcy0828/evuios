//! 给做商店的应用用。检查、请车主确认和安装都由 EvuiOS 做，商店只说要装哪一个。
import { call, EvuiError, netFetch, on } from './client';
import { type DownloadOptions, netDownload, type SaveOptions, writeFile } from './files';

export async function install(app_id: string, { source, onProgress }: { source?: string } & Pick<SaveOptions, 'onProgress'> = {}) {
  const off = onProgress && on('store.progress', (e) => e.app_id === app_id && e.state !== 'over' && onProgress(e.have, e.all));
  return call('store.install', { app_id, ...(source && { source }) }).finally(off);
}

/** 正在下载的安装包放在这里，装完就删。 */
const HERE = 'cache/evuios-install';
let running = 0;

export type InstallOptions = Pick<DownloadOptions, 'headers' | 'onProgress' | 'signal'> & {
  /** 签名文件的网址，不写就是应用包的网址加上 `.sig.json`。 */
  signature?: string | URL;
};

export async function installFrom(url: string | URL, { signature, ...options }: InstallOptions = {}) {
  // 上次页面关得太早，没来得及删的。
  if (running++ === 0) await call('files.delete', { path: HERE });
  const from = new URL(url);
  const file = `${HERE}/${crypto.getRandomValues(new Uint32Array(3)).join('')}.evpkg`;
  const signed = new URL(signature ?? from);
  if (!signature) signed.pathname += '.sig.json';
  try {
    const { onProgress, ...rest } = options;
    const r = await netFetch(signed, rest);
    if (r.ok) await writeFile(`${file}.sig.json`, await r.arrayBuffer());
    else if (r.status !== 404) throw new EvuiError('network_failed', `读不到签名文件，对方回答 ${r.status}`);
    await netDownload(from, file, options);
    return await call('store.install', { file });
  } finally {
    running--;
    for (const path of [file, `${file}.sig.json`]) call('files.delete', { path }).catch(() => {});
  }
}
