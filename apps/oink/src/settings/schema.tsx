import { tr } from '../i18n';
import { Icon } from 'oink-ui';
import type { ReactNode } from 'react';
import type { Platform } from '../window/DesktopWindow';
import { SHORTCUTS } from './Shortcuts';
export type SectionId = 'general' | 'appearance' | 'layout' | 'input' | 'clipboard' | 'audio' | 'shortcuts' | 'tools' | 'permissions' | 'diagnostics';
type Text = string | ((p: Platform) => string);
export interface ItemMeta {
    id: string;
    label: Text;
    desc?: Text;
    keywords?: string;
    only?: Platform;
    parent?: string;
}
export interface SectionMeta {
    id: SectionId;
    title: string;
    icon: ReactNode;
    only?: Platform;
    items: ItemMeta[];
}
export const text = (t: Text | undefined, p: Platform) => (typeof t === 'function' ? t(p) : t ?? '');
const PaletteIcon = () => (<Icon>
    <path d="M10 2.8a7.2 7.2 0 0 0 0 14.4c1 0 1.5-.6 1.5-1.4 0-.4-.2-.8-.4-1.1-.3-.3-.4-.7-.4-1.1 0-.8.7-1.5 1.5-1.5h1.6a3.9 3.9 0 0 0 3.9-3.9C17.7 5.6 14.3 2.8 10 2.8z"/>
    <circle cx="6.4" cy="9.4" r=".9" fill="currentColor" stroke="none"/>
    <circle cx="8.6" cy="6.2" r=".9" fill="currentColor" stroke="none"/>
    <circle cx="12.4" cy="6.4" r=".9" fill="currentColor" stroke="none"/>
  </Icon>);
const KeyboardIcon = () => (<Icon>
    <rect x="2.2" y="4.8" width="15.6" height="10.4" rx="2"/>
    <path d="M5.5 8.2h.01M8.5 8.2h.01M11.5 8.2h.01M14.5 8.2h.01M6.5 11.8h7"/>
  </Icon>);
const ClipboardIcon = () => (<Icon>
    <path d="M7.2 3.8H6A2 2 0 0 0 4 5.8v9.4a2 2 0 0 0 2 2h8a2 2 0 0 0 2-2V5.8a2 2 0 0 0-2-2h-1.2"/>
    <rect x="7.2" y="2.4" width="5.6" height="3" rx="1.1"/>
  </Icon>);
const SpeakerIcon = () => (<Icon>
    <path d="M3 7.6h2.6L9.4 4.4v11.2L5.6 12.4H3z"/>
    <path d="M12.6 7.2a3.6 3.6 0 0 1 0 5.6M14.8 5a6.6 6.6 0 0 1 0 10"/>
  </Icon>);
const PulseIcon = () => <Icon><path d="M2.5 10.5h3.2l2-5 3.4 9 2-4h4.4"/></Icon>;
export const SECTIONS: SectionMeta[] = [
    {
        id: 'general',
        get title() {
            return tr('通用');
        },
        icon: <Icon name="settings"/>,
        items: [
            { id: 'deviceName', get label() { return tr('settings|设备名称'); }, get desc() { return tr('本机在设备列表中显示的名称'); }, get keywords() { return tr('电脑名 计算机名 主机名 改名 重命名 本机'); } },
            { id: 'launchAtLogin', get label() {
                    return tr('开机自动启动');
                }, get desc() {
                    return tr('登录系统后自动打开 Oink，在后台保持连接');
                }, get keywords() { return tr('登录 启动项 自启'); } },
            {
                id: 'showInMenuBar', label: (p) => (p === 'mac' ? tr('在菜单栏展示') : tr('在系统托盘展示')),
                desc: (p) => (p === 'mac' ? tr('关掉窗口后，也能从菜单栏的图标打开菜单和界面') : tr('关掉窗口后，也能从任务栏右侧的托盘图标打开菜单和界面')),
                get keywords() { return tr('菜单栏 托盘 图标 tray'); },
            },
            { id: 'notificationLevel', get label() { return tr('通知级别'); }, get desc() { return tr('选择本机显示的通知详细程度'); } },
            { id: 'keepAwake', get label() {
                    return tr('其他设备活动时，保持屏幕常亮');
                }, get desc() {
                    return tr('在其他设备上操作时，本机不会因为闲置而熄屏、锁屏');
                }, get keywords() { return tr('休眠 熄屏 锁屏 唤醒 其它设备活动时，本机保持屏幕点亮 其他设备活动时，保持屏幕常亮'); } },
            { id: 'autoUnlock', get label() { return tr('自动解锁本机'); },
              get desc() { return tr('本机锁定时，从其它设备移入指针，或其它设备开启“同步解锁其它设备”后被解锁时，自动解锁本机。需要输入登录密码，密码加密储存在本地。'); },
              get keywords() { return tr('解锁 锁屏 密码 登录 自动登录 自动解锁'); } },
            { id: 'syncUnlock', get label() { return tr('同步解锁其它设备'); },
              get desc() { return tr('本机解锁后，同时解锁已开启“自动解锁本机”的其它设备。'); },
              get keywords() { return tr('解锁 同步解锁 锁屏 一起解锁 全部解锁'); } },
            { id: 'syncLock', get label() { return tr('同步锁定其它设备'); },
              get desc() { return tr('手动锁定本机时，同步锁定其它已连接的设备'); },
              get keywords() { return tr('锁屏 同步锁定 一起锁定'); } },
            { id: 'confirmQuit', get label() {
                    return tr('退出前确认');
                }, get desc() {
                    return tr('从主界面退出 Oink 时二次确认');
                }, get keywords() { return tr('退出 关闭 确认 在退出前确认 退出前确认'); } },
            { id: 'escStop', get label() {
                    return tr('长按 Esc 5 秒暂停设备组共享');
                }, get desc() {
                    return tr('Oink 故障或找不到指针时，强制暂停共享');
                }, get keywords() { return tr('esc 紧急 暂停 停止 全组 设备组 长按 Esc 5 秒暂停全组共享'); } },
            { id: 'blocklist', get label() {
                    return tr('屏蔽名单');
                }, get desc() {
                    return tr('名单里的设备发来的配对请求会被自动拒绝，也不会出现在附近设备里');
                }, get keywords() { return tr('屏蔽 拉黑 黑名单 拒绝 配对 设备 移除'); } },
            { id: 'version', get label() {
                    return tr('当前版本');
                }, get keywords() { return tr('版本 更新 升级 检查'); } },
            { id: 'updates', get label() { return tr('自动检查更新'); }, get desc() { return tr('在后台定时检查新版本并提示升级'); }, get keywords() { return tr('版本 更新 升级 检查 自动 后台 软件更新'); } },
            { id: 'updateChannel', get label() { return tr('更新频道'); }, get desc() { return tr('测试版会更早收到新版本，可能不够稳定'); }, get keywords() { return tr('频道 更新 测试 beta 正式 稳定'); } },
            { id: 'about', get label() {
                    return tr('关于 Oink');
                }, get desc() {
                    return tr('版本、项目主页、开源软件引用');
                }, get keywords() { return tr('about 关于 版本 开源 许可 github'); } },
            { id: 'uninstall', only: 'mac', get label() { return tr('卸载 Oink'); }, get desc() { return tr('移除 Oink 及其数据、权限和系统组件'); }, get keywords() { return tr('卸载 移除 删除 废纸篓 清除 数据 权限 卸载 Oink…'); } },
        ],
    },
    {
        id: 'appearance',
        get title() {
            return tr('外观');
        },
        icon: <PaletteIcon />,
        items: [
            { id: 'hideSponsor', get label() { return tr('隐藏赞助按钮'); }, get desc() { return tr('隐藏标题栏的赞助按钮'); }, get keywords() { return tr('赞助 sponsor hide'); } },
            { id: 'language', get label() {
                    return tr('语言');
                }, get desc() {
                    return tr('界面使用的语言');
                }, get keywords() { return tr('language 多语言 中文 英文 english'); } },
            { id: 'accent', get label() {
                    return tr('主题色');
                }, get desc() {
                    return tr('按钮、选中状态等处的强调色');
                }, get keywords() { return tr('颜色 强调色 accent'); } },
            { id: 'theme', get label() {
                    return tr('模式');
                }, get desc() {
                    return tr('浅色或深色外观');
                }, get keywords() { return tr('深色 浅色 暗色 夜间 主题 dark light'); } },
            { id: 'motion', get label() {
                    return tr('减少动画效果');
                }, get desc() {
                    return tr('减少界面里的移动、缩放动画');
                }, get keywords() { return tr('动效 动画 无障碍 reduce motion'); } },
        ],
    },
    {
        id: 'layout',
        get title() { return tr('布局'); },
        icon: <Icon name="layout"/>,
        items: [
            { id: 'manageLayouts', get label() { return tr('保存的布局'); }, get desc() { return tr('调整排列会自动保存到当前布局；切换布局会恢复它保存的排列'); }, get keywords() { return tr('布局 保存 切换 新建 重命名 删除 方案 预设 profile'); } },
            { id: 'syncSystemArrangement', get label() { return tr('允许修改本机系统屏幕排列'); }, get desc() { return tr('本机有多个屏幕时，在布局页进行的调整同步到系统屏幕排列'); }, get keywords() { return tr('显示器 屏幕 排列 系统设置 多屏 主屏 副屏 拼接 位置 允许 权限 同步调整系统屏幕排列 display arrangement'); } },
            { id: 'disableHiddenDisplays', only: 'win', parent: 'syncSystemArrangement', get label() { return tr('在系统中禁用隐藏的屏幕'); }, get desc() { return tr('隐藏屏幕会同时在系统设置中禁用它，每台设备最后一块屏幕不会被禁用'); } },
            { id: 'cornerBlock', get label() { return tr('角落屏蔽'); }, get desc() { return tr('指针不会从屏幕角落离开当前设备'); }, get keywords() { return tr('角落 边缘 屏蔽 防误触 跨屏 穿屏 离开'); } },
            // The page adds the current escape key to this description while one is set.
            { id: 'crossingResistance', get label() { return tr('跨屏阻力'); }, get desc() { return tr('指针需要在边界多推一段距离，或连续撞击边界才会跨越屏幕'); }, get keywords() { return tr('鼠标 光标 边缘 误触 误切 逃脱键 撞击 两次 切换'); } },
            // Remote pointer speed: how fast other devices' pointers cross this computer's screens.
            { id: 'pointerGain', get label() {
                    return tr('被控时指针速度增益');
                }, get desc() {
                    return tr('其他设备控制本机时，指针移动速度的倍率');
                }, get keywords() { return tr('鼠标 速度 灵敏度 加速'); } },
            { id: 'screenPointerGains', get label() { return tr('每屏远程指针速度'); }, get desc() { return tr('仅在其他设备控制这块屏幕时生效，与上方增益相乘；1 倍保持当前速度，不影响本机鼠标或触摸板'); }, get keywords() { return tr('鼠标 速度 灵敏度 加速'); } },
        ],
    },
    {
        id: 'input',
        get title() {
            return tr('键鼠');
        },
        icon: <KeyboardIcon />,
        items: [
            {
                id: 'keymap', label: (p) => (p === 'mac' ? tr('Windows 按键映射') : tr('macOS 按键映射')),
                desc: (p) => (p === 'mac' ? tr('用这台 Mac 的键盘控制 Windows 设备时，修饰键怎么对应') : tr('用这台电脑的键盘控制 Mac 时，修饰键怎么对应')),
                get keywords() { return tr('键盘 修饰键 快捷键 command option control ctrl alt win caps lock 大写 中英 输入法 映射'); },
            },
            { id: 'takeForegroundOnLeave', only: 'win', get label() { return tr('指针离开时接管前台'); }, get desc() { return tr('指针离开本机时，接管前台应用，避免本机运行读取物理按键的应用时，按键同时在两边生效。若部分应用在指针离开后行为异常，可关闭此开关。'); }, get keywords() { return tr('前台 窗口 游戏 捕获 点击 按键 全屏'); } },
            { id: 'forwardInjectedInput', only: 'win', get label() { return tr('转发程序注入的输入'); }, get desc() { return tr('关闭时，用本机控制其它设备时，本机其它程序注入的输入不转发至被控设备'); }, get keywords() { return tr('程序 注入 输入 转发 模拟 自动化 宏 辅助功能 SendInput computer use'); } },
            { id: 'quickerCompat', only: 'win', get label() { return tr('Quicker 兼容模式'); }, get desc() { return tr('使本机被控制时 Quicker 能正常使用'); }, get keywords() { return tr('Quicker 轮盘 手势 兼容'); } },
            { id: 'lowLatencyNetwork', only: 'mac', get label() { return tr('使用低延迟网络'); }, get desc() { return tr('在 Oink 转发键鼠或音频时，请求使用低延迟网络，网络带宽可能下降'); } },
            { id: 'pollLimit', get label() {
                    return tr('指针事件频率上限');
                }, get desc() {
                    return tr('限制发给其他设备的指针移动事件频率，降低网络和 CPU 占用');
                }, get keywords() { return tr('鼠标 回报率 hz 频率'); } },
            { id: 'scrollInvert', get label() {
                    return tr('鼠标滚轮反转');
                }, get desc() {
                    return tr('在使用本机鼠标时，反转滚轮滚动方向');
                }, get keywords() { return tr('滚动 方向 自然滚动'); } },
            { id: 'forwardWheelByLines', get label() { return tr('按行转发滚轮事件'); }, get desc() { return tr('开启时，被控机一次滚动的行数与本机一致；关闭时，受被控机自身滚动设置影响。如部分应用滚动出现异常，请关闭此开关。'); }, get keywords() { return tr('滚动 方向 自然滚动'); } },
            { id: 'touchpadInject', get label() {
                    return tr('注入原生触摸板事件');
                }, get desc() {
                    return tr('关闭后，手势改用快捷键映射，双指滚动改用鼠标滚轮');
                }, get keywords() { return tr('触控板 手势 precision touchpad'); }, only: 'win' },
            { id: 'nativeMultifinger', parent: 'touchpadInject', get label() { return tr('注入原生多指手势'); }, get desc() { return tr('关闭后，缩放和多指手势改用快捷键映射；不影响双指滚动'); }, get keywords() { return tr('触控板 多指 手势 缩放 捏合 快捷键 原生 precision touchpad'); }, only: 'win' },
            { id: 'macScrollFeel', parent: 'touchpadInject', get label() { return tr('模拟 Mac 触摸板滚动'); }, get desc() { return tr('被 Mac 的触摸板操控时，还原其双指滚动手感'); }, get keywords() { return tr('触控板 滚动 Mac macOS 双指 手感 惯性'); }, only: 'win' },
            { id: 'pointerTrail', get label() {
                    return tr('显示鼠标尾迹');
                }, get desc() {
                    return tr('使用本机的鼠标或触摸板时生效，包括控制其他设备时');
                }, get keywords() { return tr('指针 光标 找不到 晃动 画圈 拖尾'); } },
        ],
    },
    {
        id: 'clipboard',
        get title() {
            return tr('剪贴板');
        },
        icon: <ClipboardIcon />,
        items: [
            { id: 'clipReceive', get label() { return tr('接收其它设备复制的内容'); }, get desc() { return tr('在其它设备上复制的内容，可以在本机粘贴'); } },
            { id: 'clipSend', get label() { return tr('同步复制的内容给其它设备'); }, get desc() { return tr('本机复制的内容，可以在其它设备上粘贴'); } },
            { id: 'clipDedupe', get label() { return tr('剪贴板内容去重'); }, get desc() { return tr('连续复制相同内容时，只会同步一次，可避免与其它同步工具产生冲突'); }, get keywords() { return tr('去重 重复 同步工具 冲突 回环'); } },
            {id:'receivedFiles',get label(){return tr('收到的文件');},get desc(){return tr('从其它设备粘贴或拖拽到本机的文件');},get keywords(){return tr('收到 接收 文件 文件夹 粘贴 拖拽 管理 删除 空间 Finder Explorer');}},
            {id:'receivedCleanup',get label(){return tr('自动清理收到的文件');},get desc(){return tr('释放磁盘空间。仍在原设备上的文件可以再次下载，其他文件会被删除');},get keywords(){return tr('自动 清理 收到 文件 7天 30天 从不');}},
            { id: 'cache', get label() {
                    return tr('缓存文件');
                }, get desc() { return tr('Oink 为传输临时保存的数据'); }, get keywords() { return tr('缓存 清理 空间 磁盘 cache 目录'); } },
            { id: 'removeDsStore', only: 'mac', get label() { return tr('自动移除 .DS_Store'); }, get desc() { return tr('在向其它操作系统设备复制或拖拽文件夹时，移除其中的 .DS_Store'); } },

        ],
    },
    {
        id: 'audio',
        get title() {
            return tr('音频');
        },
        icon: <SpeakerIcon />,
        items: [
            { id: 'audioEncodingQuality', get label() { return tr('音频质量'); }, get desc() { return tr('决定转发音频到其它设备时使用的编码参数，更高质量可能引入更大延迟或带宽需求'); } },
            { id: 'audioDevice', get label() {
                    return tr('音频输出设备');
                }, get desc() {
                    return tr('音频转发到本机时，用哪个设备播放');
                }, get keywords() { return tr('扬声器 耳机 声音 出口'); } },
            { id: 'keepLocalPlayback', get label() {
                    return tr('转发同时保持本机播放');
                }, get desc() {
                    return tr('音频发送到其他设备时，本机扬声器/耳机保持播放');
                }, get keywords() { return tr('转发 声音 本机'); } },
            { id: 'virtualMicrophone', get label() { return tr('虚拟麦克风'); }, get keywords() { return tr('麦克风'); } },
            { id: 'microphoneInput', get label() { return tr('共享的麦克风'); }, get desc() { return tr('选择本机共享到其他设备的麦克风'); }, get keywords() { return tr('麦克风 输入 录音 来源 系统默认'); } },
        ],
    },
    {
        id: 'shortcuts',
        get title() {
            return tr('快捷键');
        },
        icon: <Icon name="command"/>,
        items: SHORTCUTS.map((s) => ({ id: `sc-${s.id}`, get label() { return s.label; }, get desc() { return s.desc; }, get keywords() { return `${tr('快捷键 热键')} ${s.keywords}`; } })),
    },
    {
        id: 'tools', get title() { return tr('工具'); }, icon: <Icon name="settings"/>,
        items: [{ id: 'pasteAsFile', get label() { return tr('在右键菜单添加“粘贴为文件”'); },
            desc: p => p === 'mac' ? tr('复制图片、文本时，可在 Finder 中粘贴为文件') : tr('复制图片、文本时，可在资源管理器中粘贴为文件') }],
    },
    {
        id: 'permissions',
        get title() {
            return tr('权限');
        },
        icon: <Icon name="lock"/>, only: 'mac',
        items: [
            { id: 'perm-accessibility', get label() {
                    return tr('辅助功能');
                }, get desc() {
                    return tr('用于向本机注入键鼠事件');
                }, get keywords() { return tr('权限 鼠标 隐私'); } },
            { id: 'perm-input', get label() {
                    return tr('输入监控');
                }, get desc() {
                    return tr('用于控制其它设备');
                }, get keywords() { return tr('权限 键盘 隐私'); } },
            { id: 'perm-network', get label() {
                    return tr('本地网络');
                }, get desc() {
                    return tr('用于发现和连接局域网设备');
                }, get keywords() { return tr('权限 网络 局域网 隐私'); } },
            { id: 'perm-files', get label() {
                    return tr('文件提供服务');
                }, get desc() {
                    return tr('用于向本机粘贴和拖拽文件');
                }, get keywords() { return tr('权限 文件 隐私'); } },
            { id: 'microphonePermission', get label() { return tr('麦克风'); }, get desc() { return tr('将本机麦克风共享给其他设备；仅在使用时采集'); } },
            { id: 'perm-audio', get label() {
                    return tr('系统音频录制');
                }, get desc() {
                    return tr('用于转发音频到其它设备');
                }, get keywords() { return tr('权限 声音 录音 隐私 音频录制 系统音频录制'); } },
        ],
    },
    {
        id: 'diagnostics',
        get title() {
            return tr('诊断');
        },
        icon: <PulseIcon />,
        items: [
            { id: 'onboarding', get label() { return tr('重新显示欢迎流程'); }, get keywords() { return tr('欢迎 引导 welcome onboarding show'); } },
            { id: 'logLevel', get label() {
                    return tr('日志级别');
                }, get desc() {
                    return tr('越详细，记下的信息越多，占用空间也越大');
                }, get keywords() { return tr('日志 log'); } },
            { id: 'logMaxMb', get label() {
                    return tr('日志总大小上限');
                }, get desc() {
                    return tr('超过后自动删除最旧的日志');
                }, get keywords() { return tr('日志 天 清理'); } },
            { id: 'diagnostics', get label() {
                    return tr('记录诊断信息');
                }, get desc() {
                    return tr('在本机记录连接、输入延迟等诊断数据；本地保存，不自动上传');
                }, get keywords() { return tr('诊断 调试'); } },
            { id: 'bundle', get label() {
                    return tr('保存诊断包');
                }, get desc() {
                    return tr('把日志和诊断信息打成一个包，反馈问题时附上');
                }, get keywords() { return tr('诊断包 导出 反馈 日志 诊断包保存位置 文件夹 打开 位置 路径'); } },
            { id: 'crashReports', get label() {
                    return tr('上报崩溃记录和性能数据');
                }, get desc() {
                    return tr('崩溃报告可能包含准确的系统版本号和构建号、出错线程的内部名称、操作系统模块名和代码位置，以及系统异常名。报告不包含屏幕内容、按键、文件内容、文件名、路径、设备名、用户名或异常文字。');
                }, get keywords() { return tr('崩溃 隐私 上报 统计'); } },
            { id: 'latency', get label() {
                    return tr('连接质量');
                }, get desc() {
                    return tr('最近 5 分钟每台在线设备的延迟');
                }, get keywords() { return tr('延迟 网络 ping 图表 ms'); } },
            { id: 'audioQuality', get label() { return tr('音频质量'); }, get desc() { return tr('最近 5 分钟各来源的缓冲、播放断续、补音和迟到包'); }, get keywords() { return tr('音频 缓冲 码率 断音 图表'); } },
        ],
    },
];
export const sectionsFor = (p: Platform, shortcuts = SHORTCUTS): SectionMeta[] => SECTIONS.filter((s) => !s.only || s.only === p)
    .map((s) => ({ ...s, items: (s.id === 'shortcuts' ? shortcuts.filter(row=>!row.only || row.only===p).map(row=>({id:`sc-${row.id}`,label:row.label,desc:row.desc,keywords:`${tr('快捷键 热键')} ${row.keywords}`})) : s.items).filter((i: ItemMeta) => !i.only || i.only === p) }));
/** Ignore case and Latin accents, so "area" finds "Área". Kana and Hangul are recomposed unchanged. */
export const foldText = (s: string) => s.toLowerCase().normalize('NFD').replace(/[\u0300-\u036f]/g, '').normalize('NFC');
const norm = (s: string) => foldText(s).replace(/\s+/g, '');
export function searchSections(p: Platform, query: string, shortcuts = SHORTCUTS): Map<SectionId, Set<string> | 'all'> {
    const q = norm(query);
    const out = new Map<SectionId, Set<string> | 'all'>();
    for (const s of sectionsFor(p, shortcuts)) {
        if (!q) {
            out.set(s.id, 'all');
            continue;
        }
        if (norm(s.title).includes(q)) {
            out.set(s.id, 'all');
            continue;
        }
        const hit = s.items.filter((i) => [text(i.label, p), text(i.desc, p), i.keywords ?? ''].some((t) => norm(t).includes(q)));
        if (hit.length) {
            const matches = new Set(hit.map((i) => i.id));
            // Keep dependent controls usable when search finds only a child.
            for (const item of hit) if (item.parent) matches.add(item.parent);
            for (const item of s.items) if (item.parent && matches.has(item.parent)) matches.add(item.id);
            out.set(s.id, matches);
        }
    }
    return out;
}
