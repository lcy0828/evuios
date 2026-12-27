// 在自己的工程里，`evpkg new --ts` 会把类型放进 src/evuios；这里直接用仓库里的那份。
import type { Evuios } from '../../../sdk/web/dist/index';
declare global { const evuios: Evuios }
