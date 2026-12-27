// 从名字看出是什么，怎么显示。真正能不能打开，以打开时为准。
const list = (s) => new Set(s.split(' '));
const IMAGE = list('avif bmp gif ico jfif jpeg jpg png svg webp');
/** 浏览器显示不了，也是照片。 */
const PHOTO = list('arw cr2 dng heic heif nef raw tif tiff');
const VIDEO = list('m4v mkv mov mp4 ogv webm');
const FILM = list('3gp avi flv m2ts mpeg mpg mts rm rmvb ts vob wmv');
const AUDIO = list('aac flac m4a m4b mp3 oga ogg opus wav weba');
const SOUND = list('amr ape dsf mid wma');
const PACKED = list('evpkg gz tar tgz zip');
const ARCHIVE = list('7z apk bz2 deb iso jar rar rpm squashfs tbz2 txz xz zst');
const CODE = list('bash bat c cc cfg conf config cpp css env fish go h hpp html ini java js json jsonl jsx kt lua mjs php pl plist properties py qml rb rs service sh sql swift toml ts tsx vue xml yaml yml zsh');
/** 换下来的旧日志后面有数字。 */
const LOG = /(^|\.)(log|syslog|messages|dmesg|kern|auth|daemon)(\.\d+)?$/i;
const TEXT = list('asc csv ics lrc md nfo out srt text tsv txt vcf vtt');

export const extension = (name) => { const at = name.lastIndexOf('.'); return at > 0 ? name.slice(at + 1).toLowerCase() : ''; };

/** `shown`：image video audio 能直接放；packed 能看里面有什么。 */
export function kindOf(e) {
  if (e.kind === 'dir') return { icon: 'dir', name: '文件夹' };
  if (e.kind === 'link') return { icon: 'other', name: '链接，指向的东西不在了' };
  if (e.kind !== 'file') return { icon: 'other', name: { pipe: '管道', socket: '套接字', device: '设备' }[e.kind] };
  const x = extension(e.name), upper = /\.tar\.gz$/i.test(e.name) ? 'TAR.GZ' : x.toUpperCase();
  if (LOG.test(e.name)) return { icon: 'text', name: '日志', log: true };
  if (IMAGE.has(x)) return { icon: 'image', name: `${upper} 图片`, shown: 'image' };
  if (PHOTO.has(x)) return { icon: 'image', name: `${upper} 图片` };
  if (VIDEO.has(x)) return { icon: 'video', name: `${upper} 视频`, shown: 'video' };
  if (AUDIO.has(x)) return { icon: 'audio', name: `${upper} 音频`, shown: 'audio' };
  if (SOUND.has(x)) return { icon: 'audio', name: `${upper} 音频` };
  if (FILM.has(x) && e.size > 1e6) return { icon: 'video', name: `${upper} 视频` };
  if (PACKED.has(x)) return { icon: 'zip', name: x === 'evpkg' ? 'EvuiOS 安装包' : `${upper} 压缩包`, shown: 'packed' };
  if (ARCHIVE.has(x)) return { icon: 'zip', name: `${upper} 压缩包` };
  if (CODE.has(x)) return { icon: 'code', name: x === 'sh' || x === 'bash' ? '脚本' : `${upper} 文件`, runs: x === 'sh' || x === 'bash' };
  if (TEXT.has(x)) return { icon: 'text', name: `${upper} 文件` };
  if (e.mode & 0o111 && !x) return { icon: 'program', name: '程序', runs: true };
  return { icon: x === 'pdf' ? 'text' : 'other', name: upper ? `${upper} 文件` : '文件' };
}

const TYPES = { jpg: 'image/jpeg', jpeg: 'image/jpeg', svg: 'image/svg+xml', mp3: 'audio/mpeg', m4a: 'audio/mp4', mov: 'video/quicktime', mkv: 'video/x-matroska', txt: 'text/plain', log: 'text/plain', md: 'text/markdown', csv: 'text/csv', json: 'application/json', zip: 'application/zip', gz: 'application/gzip', tgz: 'application/gzip', pdf: 'application/pdf' };
/** 交给别的应用时写的类型。 */
export function typeOf(name) {
  const x = extension(name);
  if (TYPES[x]) return TYPES[x];
  for (const [all, kind] of [[IMAGE, 'image'], [VIDEO, 'video'], [AUDIO, 'audio']]) if (all.has(x)) return `${kind}/${x}`;
  return TEXT.has(x) || CODE.has(x) ? 'text/plain' : 'application/octet-stream';
}

export const mode = (m) => [6, 3, 0].map((s) => [4, 2, 1].map((b, i) => ((m >> s) & b ? 'rwx'[i] : '-')).join('')).join('');
