import { tr } from './index';
import type { MessageKey } from './catalog';

/** User-facing text for the backend's `UserFacingProblem` codes and the UI's own failure codes. */
const PROBLEMS: Record<string, MessageKey> = {
  local_service_unavailable: '连不上 Oink 后台',
  link_lost: '连接已断开',
  timeout: '操作超时',
  no_route: '没有通往目标网络的路由',
  no_network_interface: '没有可用的网络接口',
  peer_unreachable: '目标设备不可达',
  socket_error: '网络套接字异常',
  network_stopped: '网络服务已停止',
  invalid_address: '请输入有效的 IPv4 地址和端口',
  storage_full: '存储空间已满',
  invalid_value: '设置值无效',
  state_conflict: '状态已变化，请重试',
  stale_boot: '设备已重新启动，请重试',
  not_member: '设备不在当前设备组中',
  resource_fault: '共享功能不可用',
  apply_failed: '无法应用设置',
  not_exit: '音频出口已变化',
  route_changed: '音频出口已变化',
  output_changed: '音频输出设备已变化',
  output_unavailable: '音频输出设备不可用',
  superseded: '已由更新的操作接替',
  unsupported_option: '不支持此设置',
  permission_required: '系统权限未授予',
  permission_denied: '系统权限被拒绝',
  capture_unavailable: '共享功能不可用',
  injection_unavailable: '无法注入输入',
  secure_input: '安全输入已启用',
  device_unavailable: '设备不可用',
  cleanup_failed: '清理未完成',
  unsupported: '不支持此操作',
  backend_failed: '后台服务异常',
  microphone_loopback: '请在来源设备选择硬件麦克风，不能共享虚拟回环输入',
  unavailable: '连不上 Oink 后台',
  outcome_unknown: '无法确认结果',
  stale_revision: '设备状态已变化，请重试',
  offline: '设备已离线',
  busy: '操作进行中',
  emergency_stop: '已收到暂停设备组共享指令',
  persistence_failed: '无法保存设置',
};

export function problemText(code: string): string {
  return tr(PROBLEMS[code] ?? '不可用');
}

/** The title and description of each start-up diagnosis, as catalogue keys. */
export const startupMessages = {
  identity_file: ['无法读取或保存本机身份', '请检查磁盘空间和文件访问权限，然后重新打开 Oink'],
  ipc: ['Oink 后台无法响应', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  pipe: ['Oink 服务无法建立连接', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  storage: ['无法读取 Oink 更新记录', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  unavailable: ['无法检查 Oink 服务', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  damaged: ['Oink 服务登记已损坏', 'Windows 无法读取 Oink 服务的配置。请下载并运行新版安装包尝试修复，配对和设置会保留'],
  waiting: ['正在等待 Oink 服务启动…', '电脑刚开机或刚装好 Oink 时，服务需要一点时间准备。准备好后会自动连接，不用做任何操作'],
  missing: ['Oink 服务没有安装', '请下载并运行新版安装包尝试修复，配对和设置会保留'],
  stopped: ['Oink 服务已停止', '请下载并运行新版安装包尝试修复，配对和设置会保留'],
  disabled: ['Oink 服务已被禁用', '请打开「服务」，把 OinkInput 的启动类型改为「自动」并启动它。服务就绪后，Oink 会自动连接'],
  session: ['请在这台电脑前登录后使用', '这个登录会话已断开，或电脑已切换到其他用户，Oink 暂时不能在这里运行。回到这台电脑前登录后会自动重试'],
  update: ['上次更新没有完成', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  registration: ['Windows 安装登记不完整', '请下载并运行新版安装包。如果 Windows 继续卸载，请等它完成后再运行一次安装包'],
  recovery: ['正在完成上次的安装或卸载…', '请稍候，完成后此窗口会自动更新'],
  removed: ['Oink 已卸载', 'Windows 已完成上次的卸载，可以关闭此窗口'],
  uninstall: ['上次卸载没有完成', '请下载并运行新版安装包。如果 Windows 继续卸载，请等它完成后再运行一次安装包'],
  rdp: ['远程桌面期间共享已暂停', '回到本机登录后自动恢复'],
  exited: ['Oink 后台启动后意外退出', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  identity: ['Oink 服务身份验证失败', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
  unknown: ['无法连接 Oink 后台', '请先重启 Windows。若问题仍在，请下载并运行新版安装包尝试修复，配对和设置会保留'],
} as const satisfies Record<string, readonly [MessageKey, MessageKey]>;
export function startupKind(raw: string): keyof typeof startupMessages {
  if (raw.startsWith('waiting:')) return 'waiting';
  if (raw === 'rdp') return raw;
  for (const code of ['missing', 'disabled', 'stopped', 'session', 'damaged', 'unavailable', 'pipe', 'ipc', 'identity_file'] as const) {
    if (raw.startsWith('startup_' + code + ':')) return code;
  }
  if (raw === 'oink_update_storage_unsafe') return 'storage';
  if (raw === 'oink_update_in_progress') return 'update';
  if (raw === 'oink_installation_registration') return 'registration';
  if (raw === 'oink_msi_recovery_running') return 'recovery';
  if (raw === 'oink_msi_recovery_removed') return 'removed';
  if (raw === 'oink_uninstall_interrupted') return 'uninstall';
  if (raw.startsWith('backend_exited:')) return 'exited';
  if (raw.startsWith('startup_identity:') || raw === 'input service identity verification failed') return 'identity';
  return 'unknown';
}
