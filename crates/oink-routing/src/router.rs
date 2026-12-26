//! Pure input-routing state machine.
//!
//! 输入：本机截获事件（同步快路径，立即返回 [`Disposition`]）、对端消息、连接/断开、时钟。
//! 输出：[`Output`] 队列（发送消息、注入、切换截获模式、状态通知），由调用方用 [`Router::drain_outputs`]
//! 取走后异步派发。运行时状态转换不做 I/O、不读系统时钟；构造时生成一次随机进程实例标识。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::Packet as Message;
use crate::control::{ControlMsg, FocusScope};
use crate::input::{InputMsg, ScrollAmount};

use oink_foundation::display::DisplayInfo;
use oink_foundation::input::{
    CaptureMode, CapturedEvent, Disposition, FeelProfile, Gesture, GesturePhase, InjectEvent, InputEvent, InputMode,
    KeyCode, MouseButton, ScrollPhase, ScrollUnit, SourceKind,
};
use oink_foundation::{DeviceId, Point, Rect};

use crate::config::{ButtonHandoff, Os, RouterConfig};
use crate::hotkey::{HotkeyBinding, Hotkeys, Mods};
use crate::layout::{LayoutQuery, ScreenId, ScreenPos};

// Scroll units are independent of real displays. Keep legacy wire values at a
// fixed canonical scale and ordinary wheel lines at the historical default 32px.
const SCROLL_PIXELS_PER_LINE: f64 = 32.0;
const LEGACY_SCROLL_REFERENCE_PER_PIXEL: f64 = 0.25 / 686.0;
// The same USB usage is keypad Clear on a Mac.
const NUM_LOCK: KeyCode = KeyCode::keyboard(0x53);

#[cfg(test)]
mod activity_tests;
mod caps;
#[cfg(test)]
mod connection_tests;
mod contacts;
mod cursor_clip;
#[cfg(test)]
mod cursor_clip_tests;
#[cfg(test)]
mod entry_policy_tests;
mod entry_protection;
mod escape_cursor;
pub use contacts::{ContactsPath, TouchpadRoute, TouchpadSource};
mod emergency_input;
mod focus_lock;
pub use focus_lock::FocusLockError;
mod fresh_join;
mod game;
mod game_capture;
mod hidden;
mod input_pair;
pub(crate) mod keyboard;
mod local_click;
mod local_modes;
mod windows_lock;
pub use windows_lock::WindowsLockPermit;
mod source_foreground;
#[cfg(test)]
mod windows_lock_tests;
use game::GameState;
pub use game::{GameMode, GameModeStatus};
pub use game_capture::PointerCaptureObservation;
pub use local_modes::{SourceDecision, SourceDestination, SourceInput};
mod button_diagnostics;
mod dnd;
mod edge;
use edge::ExitEdge;
mod gap;
mod resistance;
mod trail;
mod volume_diagnostics;
pub use button_diagnostics::{ButtonHold, ButtonRefusal, ButtonSourcePress};
pub use dnd::{
    DndCmd, DndEvent, DndIntegrity, DndPreparation, DndSourceEffect, DndTarget, IntegrityOutcome, NativeObservation,
    PhysicalObservation, RolePartition, SourcePhase,
};
use resistance::{EdgeHit, Resistance};
pub use volume_diagnostics::{VolumeAction, VolumeDecision, VolumeDestination, VolumeOriginKind};

/// 单调时钟，微秒。由调用方提供（服务进程用真实时钟，模拟器用虚拟时钟）。
pub type Micros = u64;

/// 光标离屏幕边缘多近（本机单位）算「停在边上」：macOS 光标最多到 `right - ε`，Windows 到 `right - 1`。
const EDGE_UNITS: f64 = 1.0;

/// Relative motion repair keeps its existing two-turn cadence; ordinary
/// focus/game/held snapshots are registered separately for the network heartbeat.
const RELATIVE_SYNC_EVERY: u64 = 2;

/// 消息的发送方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// 不可靠、低延迟（QUIC datagram）：游戏模式 RelativeMotion。
    Datagram,
    /// 可靠，且**发往同一设备的所有 `Reliable` 消息保持发送顺序**（同一条有序流）：
    /// 焦点移交必须先于随后的按键到达。
    Reliable,
}

/// 路由的输出，由调用方异步执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionKind {
    Handoff,
    Refused,
    Lock,
    Unlock,
    ReturnHome,
    FocusAccepted,
    GapDepart,
    GapReturn,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionReason {
    EdgeCrossed,
    Locked,
    Paused,
    GameMode,
    HeldButtons,
    NotControllable,
    Resistance,
    PreviousInstance,
    Stale,
    Accepted,
    UserRequest,
    GapTravel,
    NoTarget,
}
/// Optional fixed-size evidence sink. Implementations must never allocate, wait or format here.
#[derive(Clone, Copy, Debug)]
pub enum TrailStage {
    Source,
    Converted,
}
#[derive(Clone, Copy, Debug)]
pub struct DepartureEvidence<'a> {
    pub pointer_source: Option<DeviceId>,
    pub revision: u64,
    pub bounds: Option<Rect>,
    pub point: Option<&'a ScreenPos>,
}
pub trait RoutingDiagnostics: Send + Sync {
    fn touchpad_route(&self, _record: TouchpadRoute) {}
    fn touchpad_source(&self, _record: TouchpadSource) {}
    fn held_buttons(&self, _record: ButtonRefusal) {}
    fn volume(&self, _record: VolumeDecision) {}
    fn source_decision(&self, _record: local_modes::SourceDecision) {}
    fn enabled(&self) -> bool;
    /// Reviewed static state-transition text only; never key identities or formatted payloads.
    fn log(&self, _line: u32, _message: &'static str, _epoch: u64) {}
    #[allow(clippy::too_many_arguments)]
    fn state(
        &self,
        _phase: &'static str,
        _local: DeviceId,
        _epoch: u64,
        _revision: u64,
        _pointer: Option<&ScreenPos>,
        _exit: Option<&ScreenPos>,
        _reference: Option<&str>,
        _displays: &[DisplayInfo],
        _layout: &dyn LayoutQuery,
    ) {
    }
    #[allow(clippy::too_many_arguments)]
    fn crossing(
        &self,
        _layout: Arc<dyn LayoutQuery>,
        _epoch: u64,
        _from: &ScreenPos,
        _delta: Point,
        _local: bool,
        _gap: bool,
        _to: &ScreenPos,
        _departure: DepartureEvidence<'_>,
    ) {
    }
    /// Typed route metadata; the default preserves existing diagnostic sinks.
    #[allow(clippy::too_many_arguments)]
    fn crossing_with_zone(
        &self,
        layout: Arc<dyn LayoutQuery>,
        epoch: u64,
        from: &ScreenPos,
        delta: Point,
        local: bool,
        gap: bool,
        _trigger_zone: bool,
        to: &ScreenPos,
        departure: DepartureEvidence<'_>,
    ) {
        self.crossing(layout, epoch, from, delta, local, gap, to, departure);
    }
    fn trail(
        &self,
        _stage: TrailStage,
        _epoch: u64,
        _screen: &ScreenId,
        _anchor: Point,
        _scale: Point,
        _state: &crate::control::TrailContinuation,
    ) {
    }
    fn decision(
        &self,
        kind: DecisionKind,
        reason: DecisionReason,
        epoch: u64,
        holder: DeviceId,
        target: Option<&ScreenPos>,
    );
}
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// The audio owner validates the pinned claim/output before changing native volume.
    ExitVolumeKey {
        source: oink_foundation::session::Boot,
        route: crate::input::VolumeRoute,
        press_id: u64,
        code: KeyCode,
        pressed: bool,
        repeat: bool,
        modifiers: u8,
    },
    Send {
        to: DeviceId,
        msg: Message,
        delivery: Delivery,
    },
    /// 注入到本机。
    Inject(InjectEvent),
    /// Validated explicit Windows lock, ordered with key releases.
    LockWindows(WindowsLockPermit),
    /// 切换本机截获模式（焦点离开本机时 `Remote`，回到本机且不知道光标落点时 `Local`）。
    SetMode(CaptureMode),
    /// 焦点回到本机：切回 `Local`，光标出现在 `at`（`InputBackend::restore_local`，由 backend 原子地
    /// 「放光标、切模式、显示」）。与 `SetMode` 共用模式切换的顺序（执行方按产生顺序执行两者）。
    RestoreLocal {
        at: Point,
    },
    /// 给界面、日志的状态通知。
    Status(StatusEvent),
    /// 跨设备拖放的平台操作。执行方与注入、模式切换按产生顺序执行，完成后把
    /// 结果经 [`Router::on_dnd_event`] 交回。
    Dnd(DndCmd),
    /// 光标定位拖尾：本机开始 / 停止在本机光标后面绘制拖尾。
    /// 只在状态变化时输出；执行方自己跟踪本机光标的轨迹（[`Router::local_pointer`]）。
    CursorTrail {
        active: bool,
    },
    CursorTrailResume(crate::control::TrailContinuation),
    /// Resume in physical layout space, clipped to the receiving display.
    /// This is a local rendering action; the network continuation is unchanged.
    CursorTrailResumeClipped {
        state: crate::control::TrailContinuation,
        clip: Rect,
    },
    CursorTrailDepart {
        exit: Point,
    },
    /// Declare user activity without changing focus or injecting routed input.
    UserActivity {
        from: DeviceId,
        device_name: String,
    },
    /// Physical activity on this device, including input forwarded to a peer.
    LocalUserActivity,
    /// Refresh OS input-idle accounting for one real activity pulse. Never renewed
    /// by a timer, and gated by sharing plus `wake_displays_on_input`.
    ResetUserIdle,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StatusEvent {
    /// Cmd/Win volume control consumed on the focus source. The audio owner
    /// adjusts its local forwarding gain or toggles forwarding mute.
    AudioVolumeKey {
        code: KeyCode,
    },
    TouchpadContacts {
        mode: crate::contacts::Mode,
        frames: u64,
        gestures: u64,
        cancelled: u64,
        ended: bool,
    },
    LocalFactsChanged,
    KeyboardDisabled(bool),
    MouseDisabled(bool),
    InputDisablesReleased,
    ScreenLocalInput(bool),
    GameMode(GameModeStatus),
    /// Ordered transition of this device's own game mode, independent of group
    /// pointer focus. Used for owner-local entry/exit notifications.
    LocalGameMode(bool),
    /// Ordered change to this device's retained lock policy, independent of focus visits.
    LocalPointerLock(bool),
    /// Ordered local observation; snapshots can coalesce rapid lock transitions.
    FocusLock {
        holder: Option<DeviceId>,
    },
    Focus(FocusInfo),
    PeerTimedOut(DeviceId),
    PeerRecovered(DeviceId),
    /// 路由使用的布局重新编译了（显示器变化、设备上线 / 离线、布局被编辑）。
    LayoutChanged,
    /// Peer display metadata changed without changing the compiled topology.
    PeerDisplaysChanged(DeviceId),
    /// 紧急暂停：`origin` 上的用户长按了 Esc（或按了组合键），本机已暂停共享、回到本机。
    /// 服务进程据此保存暂停状态、通知界面（`origin` 是本机时把主窗口弹到前台）。
    EmergencyStop {
        origin: DeviceId,
    },
    /// 本机键盘按下了一个全局快捷键：这组按键已吞掉；焦点锁已在回调请求，其余由服务进程执行
    /// （界面 API 的 `HotkeyAction` 名字，例如 `"toggle_sharing"`）。
    Hotkey {
        action: String,
    },
    MouseShortcutRecorded {
        token: String,
        keys: Vec<String>,
    },
}

/// 本机所知的焦点。
#[derive(Clone, Debug, PartialEq)]
pub struct FocusInfo {
    pub epoch: u64,
    pub holder: DeviceId,
    /// 焦点在本机时，指针所在的屏幕与位置。
    pub pointer: Option<ScreenPos>,
}

/// Group claim and its current incarnation proof, separate from a local island cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupFocusStatus {
    pub epoch: u64,
    pub holder: Option<DeviceId>,
    pub valid: bool,
    pub participating: bool,
    pub independent: bool,
    pub locked_device: Option<DeviceId>,
}

impl Default for GroupFocusStatus {
    fn default() -> Self {
        Self {
            epoch: 0,
            holder: None,
            valid: false,
            participating: false,
            independent: true,
            locked_device: None,
        }
    }
}

// One target, independent finger and momentum lifetimes. Native traces showed a new
// finger scroll while the previous source momentum was still being delivered.
#[derive(Clone, Copy, Debug)]
struct ScrollRoute<T> {
    target: T,
    fingers: bool,
    momentum: bool,
    mac_direction: MacScrollSequence,
}

#[derive(Clone, Copy, Debug)]
struct MacScrollDirection {
    source: bool,
    target: bool,
}

// A new pan can overlap old inertia. Keep the lift's decision until its
// MomentumBegan, independently of the fingers and any previous momentum.
#[derive(Clone, Copy, Debug, Default)]
struct MacScrollSequence {
    fingers: Option<MacScrollDirection>,
    lifted: Option<MacScrollDirection>,
    momentum: Option<MacScrollDirection>,
}

impl MacScrollSequence {
    fn direction(
        &mut self,
        phase: ScrollPhase,
        begin: impl FnOnce() -> MacScrollDirection,
    ) -> Option<MacScrollDirection> {
        match phase {
            ScrollPhase::None => None,
            ScrollPhase::Began => {
                self.fingers = Some(begin());
                self.fingers
            }
            ScrollPhase::Changed => self.fingers,
            ScrollPhase::Ended => {
                self.lifted = self.fingers.take();
                self.lifted
            }
            ScrollPhase::Cancelled => self.fingers.take().or_else(|| self.lifted.take()),
            ScrollPhase::MomentumBegan => {
                self.momentum = self.lifted.take();
                self.momentum
            }
            ScrollPhase::Momentum => self.momentum,
            ScrollPhase::MomentumEnded => self.momentum.take(),
        }
    }
}
impl<T: Copy> ScrollRoute<T> {
    fn new(target: T) -> Self {
        Self {
            target,
            fingers: true,
            momentum: false,
            mac_direction: MacScrollSequence::default(),
        }
    }
    fn phase(&mut self, phase: ScrollPhase) -> bool {
        match phase {
            ScrollPhase::Began => self.fingers = true,
            ScrollPhase::Ended | ScrollPhase::Cancelled => self.fingers = false,
            ScrollPhase::MomentumBegan => self.momentum = true,
            ScrollPhase::MomentumEnded => self.momentum = false,
            _ => {}
        }
        matches!(phase, ScrollPhase::Cancelled | ScrollPhase::MomentumEnded) && !self.fingers && !self.momentum
    }
}

/// 源端：一个按下的键 / 按钮发往了哪里（按下时的目标即抬起时的目标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Target {
    /// 放行给本机系统。
    Local,
    /// 由路由注入到本机（焦点回到本机时补发的修饰键）。
    LocalInjected,
    Remote(DeviceId),
    /// 目标设备已断开：抬起时静默吞掉。
    Dropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HeldItem {
    Key(KeyCode),
    Button(MouseButton),
}

#[derive(Debug)]
struct Peer {
    touchpad_contacts: Option<u8>,
    touchpad_options: bool,
    scroll_pixels: bool,
    /// Negotiated `oink.pointer.move-hidden/1`: accepts explicit hidden-screen entry.
    pointer_move_hidden: bool,
    local_click: bool,
    connected: bool,
    name: String,
    os: Os,
    feel: FeelProfile,
    displays: Vec<DisplayInfo>,
    /// SessionInit confirms whether this endpoint can receive input.
    sharing: bool,
    /// 当前对端路由实例；连接变化不会清除，FocusState 持续确认。
    session: Option<[u8; 16]>,
    /// 已收到本次连接的初始焦点／实例通告，可以向它移交。
    focus_ready: bool,
    /// 防止乱序通告把已经替换的旧实例复活。
    retired_sessions: HashSet<[u8; 16]>,
}

impl Peer {
    fn new(_now: Micros) -> Self {
        Self {
            touchpad_contacts: None,
            touchpad_options: false,
            scroll_pixels: false,
            pointer_move_hidden: false,
            local_click: false,
            connected: false,
            name: String::new(),
            os: Os::Other,
            feel: FeelProfile::default(),
            displays: Vec::new(),
            sharing: true,
            session: None,
            focus_ready: false,
            retired_sessions: HashSet::new(),
        }
    }
}

/// 目标端：为某个源（`origin`）注入并仍按着的键和按钮。
#[derive(Debug, Default)]
struct OriginHeld {
    /// 源的键码 → 按下时实际注入的键码（输入转换后）。
    keys: HashMap<KeyCode, KeyCode>,
    buttons: HashSet<MouseButton>,
    /// 按着的键已注入的重复序号（`KeyRepeat::n`），用于丢弃重复投递。
    repeats: HashMap<KeyCode, u32>,
}

#[derive(Clone, Debug)]
enum VolumeTarget {
    Exit {
        route: crate::input::VolumeRoute,
        press_id: u64,
    },
    Forwarding,
}

/// 输入路由状态机。每台设备一个。
pub struct Router {
    cfg: RouterConfig,
    admitted_boots: HashMap<DeviceId, oink_foundation::session::Boot>,
    /// 当前使用的布局查询（配置模块编译后发布）。
    layout: Arc<dyn LayoutQuery>,
    game: GameState,
    last_game_status: Option<GameModeStatus>,
    /// 光标定位拖尾：源端的画圈识别与焦点机的绘制状态。
    trail: trail::TrailState,
    gap: Option<gap::GapTravel>,
    gap_input: gap::GapInput,
    last_user_activity: Option<Micros>,
    last_local_user_activity: Option<Micros>,
    /// Group-visible manual focus lock, including the last unlock tombstone.
    focus_lock: Option<crate::control::FocusLock>,
    /// Device policy survives departures; focus_lock only describes an active pin.
    owner_pointer_locked: bool,
    /// Physical-source escape snapshots received on each admitted input stream.
    lock_escape_sources: HashSet<DeviceId>,
    lock_escape_keys: HashSet<KeyCode>,
    last_lock_escape: bool,
    lock_escape_target: Option<DeviceId>,
    /// 共享暂停：本机自成一岛，不接受其他设备的焦点与输入。
    paused: bool,
    fully_paused: bool,
    capture_available: bool,
    keyboard: keyboard::Keyboard,
    windows_lock: windows_lock::State,
    displays: Vec<DisplayInfo>,
    display_revision: u64,
    feel: FeelProfile,
    edge_regions: Vec<oink_foundation::input::EdgeResistanceRegion>,

    // ---- 焦点 ----
    epoch: u64,
    holder: DeviceId,
    /// 本次 Router 的身份，重启换新；链路变化保留。
    session: [u8; 16],
    /// 产生当前 claim 时的参与实例快照，gossip 原样保存。
    focus_scope: Option<FocusScope>,
    /// We have a usable focus proof. A fresh source can use it for keys alone.
    focus_joined: bool,
    /// Independent mouse, even if the effective keyboard holder is remote.
    fresh_join: bool,
    /// 本机光标位置（焦点在本机时即全局指针）。
    pointer: Option<ScreenPos>,
    local_cursor: Option<ScreenPos>,
    /// A shared pointer departed; own mouse-local use can reveal this cursor
    /// independently of the group holder, including during gap travel.
    local_mouse_hidden: bool,
    /// 焦点离开本机时的位置：收回焦点时光标回到这里。
    exit_point: Option<ScreenPos>,
    last_pointer_source: Option<DeviceId>,
    /// Actual source/target of this Mac's control session. Group focus alone
    /// also changes on uninvolved peers. Never used to make routing decisions.
    #[cfg(any(target_os = "macos", test))]
    control_peer: Option<DeviceId>,
    /// 本机作为源时换算位移的参考屏。
    ref_display: Option<String>,
    /// 当前外缘上的本机阻力累计（达标前焦点仍在本机）。
    resistance: Option<Resistance>,
    /// The last refused push at a resisted edge, for double hits.
    edge_hit: Option<EdgeHit>,
    /// 本机所知的组内焦点：第 `epoch` 次移交后的焦点机。通常与 `holder` 相同；焦点机断线、
    /// 暂停、没有确认移交时本机只在本机收回焦点（「岛」），这时 `holder` 是本机而 `claim` 仍是它。
    /// 通告（`FocusState`）里发的是 `claim`，所以岛不会把焦点「抢」过来。
    claim: DeviceId,
    /// 本机是源、而焦点机通告的焦点落后于本机（它可能没收到 `FocusEnter`）：从何时开始。
    /// 超过心跳超时仍未确认就只在本机收回焦点。
    unconfirmed_since: Option<Micros>,
    /// 本机是因为连接问题（焦点机断线、超时、单向不通、没有确认移交）才成为岛的，并且之后本机没有
    /// 用过键鼠：焦点机恢复且仍持有焦点时重新加入（本机再次作为源）。
    rejoin: bool,
    /// 本机是从第三台设备的 `FocusState` 得知自己是第 `epoch` 次移交的焦点机、就此接过焦点的，交出方的
    /// `FocusEnter { epoch }` 还没到（直连慢了一点，别的设备的通告先到）。它到达时照常处理（光标放到进入点、
    /// 采用键盘状态、带着的拖拽开始），而不是当作已知的焦点忽略。本机用过自己的键鼠、焦点变化时清除。
    enter_due: Option<u64>,
    /// The reliable FocusEnter may be lost while its input pair is replaced.
    /// Keep the exact entry until the target confirms this claim.
    pending_focus_entry: Option<(DeviceId, ControlMsg)>,

    // ---- 紧急暂停 ----
    /// 本机因紧急暂停而暂停：触发它的设备。
    emergency: Option<DeviceId>,
    /// 本机键盘上的 Esc 从何时开始按住（长按触发）。
    esc_down_at: Option<Micros>,
    physical_keys: HashSet<KeyCode>,
    escape_consumed: bool,
    pause_all_consumed: HashSet<KeyCode>,
    volume_exit: Option<Arc<dyn Fn() -> Option<crate::input::VolumeRoute> + Send + Sync>>,
    mac_scroll_probe: Option<fn() -> bool>,
    modifier_release_probe: Option<Arc<dyn Fn(u8) -> u8 + Send + Sync>>,
    volume_press_id: u64,
    volume_keep_local: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    volume_notifications:
        Option<Arc<dyn Fn() -> Option<oink_foundation::input::RecentAudioNotifications> + Send + Sync>>,
    local_volume_origin: Option<crate::input::VolumeKeyOrigin>,
    remote_volume_origins: HashMap<DeviceId, (crate::input::VolumeKey, crate::input::VolumeKeyOrigin)>,
    volume_targets: HashMap<(DeviceId, KeyCode), VolumeTarget>,
    trail_probe: Option<Arc<dyn Fn(Point) -> Option<crate::control::TrailContinuation> + Send + Sync>>,
    /// 全局快捷键：在本机键盘上识别，不论焦点在哪台设备。
    hotkeys: Hotkeys,
    // A consumed DOWN owes an UP even when pause clears ordinary routing holds.
    consumed_mouse_shortcuts: HashSet<MouseButton>,
    mouse_release_actions: HashMap<MouseButton, String>,
    mouse_shortcut_recording: Option<(String, Micros)>,

    // ---- 源端 ----
    keys: HashMap<KeyCode, Vec<Target>>,
    buttons: HashMap<MouseButton, Target>,
    button_diagnostics: button_diagnostics::State,
    cursor_clip: cursor_clip::CursorClip,
    entry_protection: entry_protection::EntryProtectionState,
    scroll_target: Option<ScrollRoute<Target>>,
    /// 一次触摸板手势（`InputEvent::Gesture`）从开始到结束锁定的目标。
    gesture_lock: Option<Target>,
    source_gesture: Option<Gesture>,
    motion_seq: u64,
    /// 按着的键已发出的自动重复次数（`KeyRepeat::n`）。
    key_repeats: HashMap<KeyCode, u32>,
    caps_press: Option<caps::CapsPress>,
    mac_caps_switch: bool,
    /// Fn routing policy is frozen for a physical gesture, like its target mapping.
    fn_sync_held: bool,

    // ---- 目标端 ----
    held: HashMap<DeviceId, OriginHeld>,
    key_refs: HashMap<KeyCode, u32>,
    injected_key_observer: Option<fn(KeyCode, bool)>,
    input_transforms: HashMap<DeviceId, oink_foundation::input_transform::InputTransform>,
    local_mapped: HashMap<KeyCode, KeyCode>,
    local_rewrite: Option<oink_foundation::input::LocalRewrite>,
    button_refs: HashMap<MouseButton, u32>,
    /// 本机已不是焦点机时转发出去的按下：(源, 键/按钮) → 转发目标，抬起走同一路径。
    forwarded: HashMap<(DeviceId, HeldItem), DeviceId>,
    /// Actual previous hops for each remote press, including a direct modifier snapshot.
    press_routes: HashMap<(DeviceId, HeldItem), HashSet<DeviceId>>,
    /// Keep empty routes too: a lost forwarded release must heal on later HeldSyncs.
    forwarded_sync: HashSet<(DeviceId, DeviceId)>,
    /// 已开始且焦点未变化的滚动：源 → 实际接收端（包括本机）；换焦点即清空。
    scroll_fwd: HashMap<DeviceId, ScrollRoute<DeviceId>>,
    /// 触摸板 Gesture 仍保留原始转发目标，不采用滚动的丢弃规则。
    gesture_fwd: HashMap<DeviceId, DeviceId>,
    /// 为某个源注入、还没结束的手势（源断线时补一个取消，Dock 不会停在半途）。
    gesture_active: HashMap<DeviceId, Gesture>,
    touchpad_contacts: Option<u8>,
    accept_contacts: bool,
    multifinger: HashMap<DeviceId, contacts::MultiFinger>,
    pending_contacts: contacts::PendingContacts,
    contacts: crate::contacts::Source,
    contacts_target: Option<DeviceId>,
    contacts_received: Option<(DeviceId, u32)>,
    contacts_observed: bool,
    contacts_healthy: bool,

    // ---- 跨设备拖放 ----
    dnd: dnd::Dnd,
    local_click: local_click::State,

    // ---- 对端 ----
    peers: BTreeMap<DeviceId, Peer>,
    sync_seq: u64,
    next_sync: Option<Micros>,

    out: Vec<Output>,
    diagnostics: Option<Arc<dyn RoutingDiagnostics>>,
}

impl std::fmt::Debug for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Router")
            .field("device", &self.cfg.device)
            .field("epoch", &self.epoch)
            .field("holder", &self.holder)
            .field("pointer", &self.pointer)
            .finish_non_exhaustive()
    }
}

impl Router {
    pub fn new(cfg: RouterConfig, layout: Arc<dyn LayoutQuery>) -> Self {
        let me = cfg.device;
        let mut session = [0; 16];
        getrandom::fill(&mut session).expect("routing session entropy");
        let admitted_boots = HashMap::from([(me, cfg.boot)]);
        let game = GameState::for_owner(cfg.settings.game_mode_preference);
        let mut router = Self {
            cfg,
            admitted_boots,
            layout,
            game,
            last_game_status: None,
            trail: Default::default(),
            gap: None,
            gap_input: Default::default(),
            last_user_activity: None,
            last_local_user_activity: None,
            focus_lock: None,
            owner_pointer_locked: false,
            lock_escape_sources: HashSet::new(),
            lock_escape_keys: HashSet::new(),
            last_lock_escape: false,
            lock_escape_target: None,
            paused: false,
            fully_paused: false,
            capture_available: true,
            keyboard: Default::default(),
            displays: Vec::new(),
            display_revision: 0,
            feel: FeelProfile::default(),
            epoch: 0,
            holder: me,
            session,
            focus_scope: None,
            focus_joined: false,
            fresh_join: true,
            pointer: None,
            local_cursor: None,
            local_mouse_hidden: false,
            exit_point: None,
            last_pointer_source: None,
            #[cfg(any(target_os = "macos", test))]
            control_peer: None,
            ref_display: None,
            resistance: None,
            edge_hit: None,
            edge_regions: Vec::new(),
            claim: me,
            unconfirmed_since: None,
            rejoin: false,
            enter_due: None,
            pending_focus_entry: None,
            emergency: None,
            esc_down_at: None,
            physical_keys: HashSet::new(),
            escape_consumed: false,
            pause_all_consumed: HashSet::new(),
            volume_exit: None,
            mac_scroll_probe: None,
            modifier_release_probe: None,
            volume_press_id: 0,
            volume_keep_local: None,
            volume_notifications: None,
            local_volume_origin: None,
            remote_volume_origins: HashMap::new(),
            volume_targets: HashMap::new(),
            trail_probe: None,
            hotkeys: Hotkeys::default(),
            consumed_mouse_shortcuts: HashSet::new(),
            mouse_release_actions: HashMap::new(),
            mouse_shortcut_recording: None,
            windows_lock: Default::default(),
            keys: HashMap::new(),
            buttons: HashMap::new(),
            button_diagnostics: Default::default(),
            cursor_clip: Default::default(),
            entry_protection: Default::default(),
            scroll_target: None,
            gesture_lock: None,
            source_gesture: None,
            motion_seq: 0,
            key_repeats: HashMap::new(),
            caps_press: None,
            mac_caps_switch: false,
            fn_sync_held: false,
            held: HashMap::new(),
            key_refs: HashMap::new(),
            injected_key_observer: None,
            input_transforms: HashMap::new(),
            local_mapped: HashMap::new(),
            local_rewrite: None,
            button_refs: HashMap::new(),
            forwarded: HashMap::new(),
            press_routes: HashMap::new(),
            forwarded_sync: HashSet::new(),
            scroll_fwd: HashMap::new(),
            gesture_fwd: HashMap::new(),
            gesture_active: HashMap::new(),
            touchpad_contacts: None,
            accept_contacts: true,
            multifinger: HashMap::new(),
            pending_contacts: contacts::PendingContacts::default(),
            contacts: Default::default(),
            contacts_target: None,
            contacts_received: None,
            contacts_observed: false,
            contacts_healthy: false,
            dnd: dnd::Dnd::default(),
            local_click: Default::default(),
            peers: BTreeMap::new(),
            sync_seq: 0,
            next_sync: None,
            out: Vec::new(),
            diagnostics: None,
        };
        router.last_game_status = Some(router.game_mode());
        router
    }

    // ================= 公共接口 =================

    /// 本次路由进程实例，用于诊断与显式构造测试移交；重连时不变。
    pub fn routing_session(&self) -> [u8; 16] {
        self.session
    }

    pub fn device(&self) -> DeviceId {
        self.cfg.device
    }

    pub fn config(&self) -> &RouterConfig {
        &self.cfg
    }

    pub fn set_settings(&mut self, settings: crate::config::RoutingSettings) {
        self.forget_edge_pressure();
        let dnd_was = self.dnd_enabled();
        self.apply_source_modes(settings.mouse_mode, settings.keyboard_mode);
        self.set_accept_contacts(settings.accept_contacts);
        if self.cfg.settings.mac_scroll_feel != settings.mac_scroll_feel
            || self.cfg.settings.touchpad_injection != settings.touchpad_injection
            || self.cfg.settings.native_multifinger != settings.native_multifinger
        {
            self.retire_received_multifinger();
        }
        if self.cfg.settings.forward_gestures && !settings.forward_gestures {
            self.cancel_source_contacts();
            self.cancel_local_gesture();
            if self
                .scroll_target
                .is_some_and(|route| matches!(route.target, Target::Remote(_)))
            {
                self.cancel_source_scroll();
            }
        }
        let preference_changed = self.cfg.settings.game_mode_preference != settings.game_mode_preference;
        self.cfg.settings = settings;
        self.publish_lock_escape();
        if preference_changed {
            self.apply_game_preference();
        }
        if self.dnd_enabled() != dnd_was {
            if !self.dnd_enabled() {
                self.dnd_abort("drag and drop turned off");
            }
            self.broadcast_dnd_caps();
        }
    }

    /// 使用调用方管理的布局（测试、模拟器）。之后路由不再维护布局数据。
    pub fn set_layout(&mut self, layout: Arc<dyn LayoutQuery>) {
        self.gap_cancel();
        self.forget_edge_pressure();
        self.layout = layout;
        self.diagnostic_state("layout_applied");
    }

    /// 本机显示器变化（启动时也调用一次）。会通告给已连接的设备。
    pub fn set_local_displays(&mut self, displays: Vec<DisplayInfo>) {
        self.forget_edge_pressure();
        if self.diagnostics.as_ref().is_some_and(|d| d.enabled()) && self.displays != displays {
            self.display_revision += 1;
        }
        self.displays = displays;
        if self.displays.is_empty() {
            self.set_owner_pointer_locked(false);
        }
        if self.displays.is_empty() && self.locked_device() == Some(self.me()) {
            self.end_focus_lock();
        }
        self.gap_cancel();
        let me = self.me();
        let remap = |pos: &ScreenPos| {
            let display = self.displays.iter().find(|d| d.key == pos.screen.display).or_else(|| {
                self.displays.iter().min_by(|a, b| {
                    let distance = |d: &DisplayInfo| {
                        let p = d.bounds.clamp(pos.local);
                        (p.x - pos.local.x).hypot(p.y - pos.local.y)
                    };
                    distance(a).total_cmp(&distance(b))
                })
            })?;
            Some(ScreenPos::new(
                ScreenId::new(me, display.key.clone()),
                display.bounds.clamp(pos.local),
            ))
        };
        self.pointer = self.pointer.as_ref().and_then(remap);
        self.local_cursor = self.local_cursor.as_ref().and_then(remap);
        self.exit_point = self.exit_point.as_ref().and_then(remap);
        if self
            .ref_display
            .as_ref()
            .is_some_and(|key| !self.displays.iter().any(|d| &d.key == key))
        {
            self.ref_display = self
                .displays
                .iter()
                .find(|d| d.is_primary)
                .or(self.displays.first())
                .map(|d| d.key.clone());
        }
        if self.holder != me && (!self.mouse_local() || self.local_mouse_hidden) && !self.displays.is_empty() {
            // Refresh the native source park/owned clip too; its old display may
            // have disappeared or its center may be outside the new mode.
            self.out.push(Output::SetMode(CaptureMode::Remote {
                park: self.park_point(),
            }));
        }
        self.diagnostic_state("displays_applied");
        self.out.push(Output::Status(StatusEvent::LocalFactsChanged));
    }

    /// Query the local audio worker’s live forwarding destination.
    pub fn set_diagnostics(&mut self, diagnostics: Arc<dyn RoutingDiagnostics>) {
        self.button_diagnostics.end_episode();
        self.diagnostics = Some(diagnostics);
    }
    fn diagnostic_log(&self, line: u32, message: &'static str, epoch: u64) {
        if let Some(sink) = &self.diagnostics
            && sink.enabled()
        {
            sink.log(line, message, epoch);
        }
    }
    fn diagnostic_state(&self, phase: &'static str) {
        if let Some(sink) = &self.diagnostics
            && sink.enabled()
        {
            sink.state(
                phase,
                self.me(),
                self.epoch,
                self.display_revision,
                self.pointer.as_ref(),
                self.exit_point.as_ref(),
                self.cfg
                    .settings
                    .fixed_reference_display
                    .as_deref()
                    .or(self.ref_display.as_deref())
                    .or_else(|| self.pointer.as_ref().map(|p| p.screen.display.as_str()))
                    .or_else(|| self.displays.first().map(|d| d.key.as_str())),
                &self.displays,
                self.layout.as_ref(),
            );
        }
    }
    fn departure_evidence(&self, from: &ScreenPos) -> DepartureEvidence<'_> {
        DepartureEvidence {
            pointer_source: self.last_pointer_source,
            revision: self.display_revision,
            bounds: self
                .displays
                .iter()
                .find(|d| d.key == from.screen.display)
                .map(|d| d.bounds),
            point: self.pointer.as_ref(),
        }
    }
    fn diagnostic(&self, kind: DecisionKind, reason: DecisionReason, target: Option<&ScreenPos>) {
        if reason != DecisionReason::HeldButtons {
            self.button_diagnostics.end_episode();
        }
        if let Some(sink) = &self.diagnostics {
            if kind == DecisionKind::Refused && reason == DecisionReason::HeldButtons {
                self.diagnostic_button_refusal(sink.as_ref());
            }
            sink.decision(kind, reason, self.epoch, self.holder, target);
        }
    }
    fn refusal_reason(&self) -> DecisionReason {
        if self.locked() {
            DecisionReason::Locked
        } else if self.paused {
            DecisionReason::Paused
        } else if self.game_mode().active {
            DecisionReason::GameMode
        } else if self.handoff_blocked() {
            DecisionReason::HeldButtons
        } else {
            DecisionReason::NotControllable
        }
    }
    /// Publish locally injected holds to the native capture thread. A
    /// passed-through replacement UP must not lift another source's key,
    /// even if it arrives while this router is borrowed by a native call.
    pub fn set_injected_key_observer(&mut self, observe: fn(KeyCode, bool)) {
        for &code in self.key_refs.keys() {
            observe(code, true);
        }
        self.injected_key_observer = Some(observe);
    }

    /// Capture-owner boundary probe, never called by periodic HeldSync/tick.
    /// Returns released HID E0..E7 bits after retiring their native source holds.
    pub fn set_modifier_release_probe(&mut self, probe: Arc<dyn Fn(u8) -> u8 + Send + Sync>) {
        self.modifier_release_probe = Some(probe);
    }

    pub fn set_volume_exit_probe(&mut self, probe: Arc<dyn Fn() -> Option<crate::input::VolumeRoute> + Send + Sync>) {
        self.volume_exit = Some(probe);
    }

    /// 设置本机的全局快捷键（启动时与设置变化时调用，立即生效）。已经按下的快捷键不受影响：
    /// 它的抬起照常吞掉。
    pub fn set_hotkeys(&mut self, bindings: Vec<HotkeyBinding>) {
        self.hotkeys = Hotkeys::new(bindings);
        self.publish_lock_escape();
    }

    pub fn hotkeys(&self) -> &Hotkeys {
        &self.hotkeys
    }

    /// 仅在 Mac 间新一段触控板滚动开始时查询本机当前方向偏好。
    pub fn set_mac_scroll_probe(&mut self, probe: fn() -> bool) {
        self.mac_scroll_probe = Some(probe);
    }

    /// 本机手感档案变化（启动时也调用一次）。会通告给已连接的设备。
    pub fn set_local_feel(&mut self, feel: FeelProfile) {
        self.feel = feel;
        let msg = Message::Control(ControlMsg::Feel {
            profile: self.feel.clone(),
        });
        self.broadcast(msg);
    }

    /// 告诉路由本机光标当前位置（启动时，或平台实现发现光标被其他程序移动时）。
    pub fn set_cursor(&mut self, pos: Point) {
        let pos = self.system_clip_position(pos).map_or(pos, |at| at.local);
        let was_gap = self.gap.is_some();
        self.resistance = None;
        if let Some((key, bounds)) = self.locate(pos) {
            self.pointer = Some(ScreenPos::new(ScreenId::new(self.me(), key), bounds.clamp(pos)));
            self.local_cursor = self.pointer.clone();
        }
        if was_gap {
            self.gap_cancel();
        }
    }

    /// Adopt a fresh target readback without erasing fractional motion, gap
    /// travel or edge pressure when the physical parked point has not changed.
    /// Off-desktop / failed reads preserve the existing prediction.
    pub fn reconcile_target_cursor(&mut self, pos: Point) -> bool {
        if !self.has_pointer_focus()
            || self.paused
            || self.game_mode().active
            || !pos.x.is_finite()
            || !pos.y.is_finite()
        {
            return false;
        }
        if !self.displays.iter().any(|d| d.bounds.contains(pos)) {
            return false;
        }
        // pointer is the current physical parked point even during virtual gap
        // travel. local_cursor is a saved restore point and may be much older.
        if self.pointer.as_ref().is_some_and(|p| p.local == pos) {
            return true;
        }
        if let Some(constrained) = self.target_readback_constrained_point(pos) {
            self.pointer.as_mut().unwrap().local = constrained;
            self.local_cursor = self.pointer.clone();
            return true;
        }
        self.set_cursor(pos);
        true
    }

    /// All held input, including local pass-through keys and forwarded sequences.
    /// Maintenance tests check release directly without publishing held state to the UI.
    pub fn update_input_held(&self) -> bool {
        !self.keys.is_empty()
            || !self.buttons.is_empty()
            || !self.forwarded.is_empty()
            || self
                .held
                .values()
                .any(|held| !held.keys.is_empty() || !held.buttons.is_empty())
            || self.touchpad_contacts.is_some_and(|n| n > 0)
            || !self.gesture_active.is_empty()
            || self.scroll_target.is_some()
            || self.gesture_lock.is_some()
    }
    /// Local network priority follows a control session, not a recent-activity
    /// deadline. Keep held input across a handoff until its original release.
    #[cfg(any(target_os = "macos", test))]
    pub fn forwarding_input(&self) -> bool {
        if self.paused || self.fully_paused {
            return false;
        }
        let remote = |peer| peer != self.me() && self.input_ready(peer);
        let sharing =
            self.cfg.settings.mouse_mode == InputMode::Shared || self.cfg.settings.keyboard_mode == InputMode::Shared;
        (self.control_peer.is_some_and(remote) && (self.holder == self.me() || (self.capture_available && sharing)))
            || self
                .keys
                .values()
                .flatten()
                .chain(self.buttons.values())
                .any(|target| matches!(target, Target::Remote(peer) if remote(*peer)))
            || self.press_routes.keys().any(|(origin, _)| remote(*origin))
    }

    pub fn local_button_held(&self, button: MouseButton) -> bool {
        self.buttons.contains_key(&button)
    }

    pub fn focus(&self) -> FocusInfo {
        FocusInfo {
            epoch: self.epoch,
            holder: self.holder,
            pointer: if self.holder == self.me() {
                self.pointer.clone()
            } else {
                None
            },
        }
    }

    pub fn group_focus_status(&self) -> GroupFocusStatus {
        let valid =
            self.epoch > 0 && self.scope_allows(self.focus_scope.as_ref(), self.claim) && self.input_ready(self.claim);
        let participating = valid && !self.fresh_join && self.focus_joined && !self.paused && self.holder == self.claim;
        let locked_device = self
            .focus_lock
            .as_ref()
            .filter(|lock| {
                let session = if lock.holder == self.me() {
                    Some(self.session)
                } else {
                    self.peers.get(&lock.holder).and_then(|peer| peer.session)
                };
                valid
                    && lock.locked
                    && lock.holder == self.claim
                    && lock.epoch <= self.epoch
                    && session == Some(lock.session)
                    && self.scope_allows(Some(&lock.scope), lock.holder)
            })
            .map(|lock| lock.holder);
        GroupFocusStatus {
            epoch: self.epoch,
            holder: (self.epoch > 0).then_some(self.claim),
            valid,
            participating,
            independent: !participating,
            locked_device,
        }
    }

    /// 某个对端是否已连接且心跳正常。
    pub fn peer_alive(&self, peer: DeviceId) -> bool {
        self.reachable(peer)
    }

    /// 暂停共享：本机自成一岛——焦点留在本机、不接受其他设备的焦点与输入（抬起除外），并通告
    /// 其他设备（session admission），它们把本机当作离线。
    pub fn set_paused(&mut self, paused: bool) {
        if paused {
            self.local_click_cancel();
        }
        if paused {
            self.set_owner_pointer_locked(false);
        }
        if paused {
            self.cancel_system_clip_motion();
        }
        self.gap_cancel();
        self.forget_edge_pressure();
        if self.paused == paused {
            return;
        }
        if paused && self.locked_device() == Some(self.me()) {
            self.end_focus_lock();
        }
        if paused {
            self.cancel_caps();
        }
        self.paused = paused;
        #[cfg(any(target_os = "macos", test))]
        if paused {
            self.control_peer = None;
        }
        self.refresh_windows_locks();
        self.publish_lock_escape();
        self.last_user_activity = None;
        self.reset_game_focus();
        if !paused
            && self.fresh_join
            && self.claim != self.me()
            && self.input_ready(self.claim)
            && self.can_follow(self.focus_scope.as_ref(), self.claim)
        {
            self.follow_focus(self.epoch, self.claim);
        }
        if !paused && self.holder == self.me() {
            self.apply_game_preference();
        }
        if paused {
            self.cancel_source_contacts();
            self.retire_received_multifinger();
            // 先取消拖拽：下面释放为其他设备按着的按钮时不能把拖拽放到光标下。
            self.dnd_abort("sharing paused");
            // 焦点在别处：只在本机收回（epoch 不变，不影响其他设备）。
            self.island();
            // 为其他设备按着的键和按钮全部抬起。
            let origins: Vec<DeviceId> = self.held.keys().copied().filter(|d| *d != self.me()).collect();
            for o in origins {
                self.release_origin(o);
            }
        }
    }

    /// Local owner pause destroys input ownership. Resuming this device cannot
    /// resume any other member.
    pub fn set_fully_paused(&mut self, paused: bool) {
        if paused {
            self.release_input_disables();
        }
        self.set_input_suspended(paused);
    }

    /// Capture suspension for sleep, update preparation, and session teardown is
    /// not an owner pause. It must not clear the user's source disable choices.
    pub fn set_input_suspended(&mut self, paused: bool) {
        if self.fully_paused == paused {
            return;
        }
        self.fully_paused = paused;
        self.keyboard.cancel_release_hold();
        self.set_paused(paused);
        if paused {
            self.release_local_transformed();
            self.dnd_abort("device paused");
            let origins: std::collections::HashSet<_> =
                self.held.keys().chain(self.gesture_active.keys()).copied().collect();
            for origin in origins {
                self.release_origin(origin);
            }
            self.keys.clear();
            self.buttons.clear();
            self.button_diagnostics.release_origin(self.me());
            self.key_repeats.clear();
            self.forwarded.clear();
            self.press_routes.clear();
            self.forwarded_sync.clear();
            self.scroll_fwd.clear();
            self.gesture_fwd.clear();
            self.scroll_target = None;
            self.gesture_lock = None;
            self.enter_due = None;
            self.unconfirmed_since = None;
            self.rejoin = false;
            self.claim = self.me();
            self.holder = self.me();
            self.lock_escape_target = None;
            self.lock_escape_sources.clear();
            self.focus_scope = None;
            self.focus_joined = false;
            getrandom::fill(&mut self.session).expect("routing session entropy");
            self.out.retain(|out| !matches!(out, Output::Send { .. }));
        } else {
            if self.keyboard_disabled() {
                // Keys admitted during pause must be released before the saved guard resumes.
                self.retire_source_keyboard();
            }
            self.emergency = None;
        }
    }

    pub fn fully_paused(&self) -> bool {
        self.fully_paused
    }

    /// Retained for v1 facts. Hiding a screen never forces a local fallback.
    pub fn screen_local_input(&self) -> bool {
        false
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// 把指针召回本机（快捷键「把指针召回本机」）：焦点在其他设备上（包括本机正作为源、以及只在
    /// 本机收回了焦点的岛以外的一切情况）时收回到本机，光标出现在本机主屏中央；焦点已在本机时不动。
    /// 保留设备自己的指针锁偏好，并通告新的焦点（epoch + 1）。
    pub fn return_pointer_home(&mut self) {
        if self.holder != self.me() || self.fresh_join {
            self.suspend_focus_lock();
        }
        self.diagnostic(DecisionKind::ReturnHome, DecisionReason::UserRequest, None);
        if self.pointer_in_gap() {
            self.pointer = self.primary_display_center().or_else(|| self.pointer.clone());
            self.gap_cancel();
            if self.fresh_join {
                self.reclaim_focus(None);
            }
            return;
        }
        if self.holder == self.me() && !self.fresh_join {
            return;
        }
        self.resistance = None;
        self.dnd_abort("pointer called back to this device");
        let at = self
            .primary_display_center()
            .or_else(|| self.exit_point.clone())
            .or_else(|| self.pointer.clone());
        self.reclaim_focus(at);
    }

    /// Secure-desktop gaps end this keyboard/mouse's gestures immediately. This is
    /// a source gate, not sharing pause: other devices may still control this machine.
    pub fn set_capture_available(&mut self, available: bool) {
        if !available {
            // The native capture generation ended; its UP can no longer arrive.
            // A fresh tap/hook must not inherit a consumed button or pending pause.
            self.consumed_mouse_shortcuts.clear();
            self.mouse_release_actions.clear();
            self.local_click_cancel();
        }
        if self.capture_available == available {
            return;
        }
        if !available {
            self.set_owner_pointer_locked(false);
            self.cancel_caps();
        }
        self.capture_available = available;
        self.refresh_windows_locks();
        if !available {
            if self.locked_device() == Some(self.me()) {
                self.end_focus_lock();
            }
            self.cancel_source_contacts();
        }
        if available {
            return;
        }
        let own_source =
            self.last_pointer_source == Some(self.me()) || !self.keys.is_empty() || !self.buttons.is_empty();
        if own_source || self.pointer_in_gap() {
            self.dnd_abort("local capture desktop unavailable");
        }
        self.release_local_transformed();
        let keys: Vec<_> = self.keys.drain().collect();
        for (code, targets) in keys {
            self.release_local_key(code, targets);
        }
        let buttons: Vec<_> = self.buttons.drain().collect();
        for (button, target) in buttons {
            self.release_local_button(button, target);
        }
        self.cancel_source_scroll();
        self.cancel_local_gesture();
        self.scroll_target = None;
        self.gesture_lock = None;
        self.esc_down_at = None;
        self.physical_keys.clear();
        self.lock_escape_keys.clear();
        self.publish_lock_escape();
        self.escape_consumed = false;
        self.pause_all_consumed.clear();
        self.resistance = None;
        if self.fresh_join {
            self.gap_cancel();
        } else if (own_source || self.pointer_in_gap()) && !self.locked() {
            self.return_pointer_home();
        }
    }

    /// Platform reports a transition to all local displays asleep.
    pub fn on_displays_asleep(&mut self) {
        self.set_owner_pointer_locked(false);
        if self.locked_device() == Some(self.me()) {
            self.end_focus_lock();
        }
        if !self.cfg.settings.return_pointer_on_display_sleep
            || self.paused
            || self.holder != self.me()
            || self.claim != self.me()
        {
            return;
        }
        let Some(source) = self.last_pointer_source else {
            return;
        };
        if source == self.me() || !self.input_ready(source) {
            return;
        }
        let Some(peer) = self.peers.get(&source) else {
            return;
        };
        let Some(display) = peer
            .displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| peer.displays.first())
        else {
            return;
        };
        let at = ScreenPos::new(ScreenId::new(source, display.key.clone()), display.bounds.center());
        if self.layout.source_requires_target(source) {
            return; // Pending geometry is allowed; an explicitly excluded physical source is not a target.
        }
        tracing::info!(
            ?source,
            epoch = self.epoch,
            "all displays asleep: returning pointer to source"
        );
        self.dnd_abort("all displays asleep");
        self.hand_off(at, self.trail_pointer());
    }

    /// 焦点在其他设备上时收回到本机（epoch + 1，通告所有设备），光标出现在 `at`。
    fn reclaim_focus(&mut self, at: Option<ScreenPos>) {
        let me = self.me();
        if self.holder == me && !self.fresh_join {
            return;
        }
        self.pending_focus_entry = None;
        let epoch = self.epoch + 1;
        self.focus_scope = Some(self.new_focus_scope());
        self.focus_joined = true;
        self.fresh_join = false;
        let peers: Vec<DeviceId> = self
            .peers
            .iter()
            .filter(|(_, p)| p.connected)
            .map(|(d, _)| *d)
            .collect();
        for d in peers {
            self.send(
                d,
                Message::Control(ControlMsg::FocusState {
                    lock_state: self.focus_lock.clone(),
                    epoch,
                    holder: me,
                    scope: self.focus_scope.clone(),
                    session: Some(self.session),
                }),
            );
        }
        self.claim = me;
        self.become_holder(epoch, at);
    }

    /// 本机所知的组内焦点 `(epoch, 焦点机)`。与 [`Router::focus`] 的 `holder` 不同时，本机是「岛」：
    /// 焦点机断线或暂停后只在本机收回了焦点。
    pub fn focus_claim(&self) -> (u64, DeviceId) {
        (self.epoch, self.claim)
    }

    // ================= 紧急暂停 =================

    /// 本机的用户要求紧急暂停（长按 Esc、组合键，或界面 / 测试直接调用）：本机立即暂停并回到本机，
    /// 不等网络；状态事件由 agent 配置 owner 发布为组暂停记录。
    pub fn trigger_emergency(&mut self) {
        let me = self.me();
        self.diagnostic_log(
            line!(),
            "emergency stop on this device: pausing sharing on every device",
            self.epoch,
        );
        tracing::warn!("emergency stop on this device: pausing sharing on every device");
        self.apply_emergency(me);
    }

    pub fn emergency(&self) -> Option<DeviceId> {
        self.emergency
    }

    /// 紧急暂停在本机生效：释放发往别处的键和按钮、释放为其他设备注入的键和按钮、暂停共享、回到本机
    /// 并显示光标。只改本机状态（「岛」：组内焦点 `claim` 不变），不依赖网络。
    fn apply_emergency(&mut self, origin: DeviceId) {
        // Escape emergency wins immediately over a mouse pause waiting for UP.
        self.mouse_release_actions.clear();
        self.set_owner_pointer_locked(false);
        self.cancel_system_clip_motion();
        self.cancel_source_contacts();
        self.cancel_local_gesture();
        self.retire_received_multifinger();
        self.cancel_caps();
        self.release_input_disables();
        self.end_focus_lock();
        self.local_click_cancel();
        let me = self.me();
        self.esc_down_at = None;
        // 源端：发往远端的抬起照常发送；本机补按的修饰键抬起；本机放行的键等物理抬起。之后的物理抬起吞掉。
        let keys: Vec<(KeyCode, Vec<Target>)> = self.keys.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (code, ts) in keys {
            let mut keep = Vec::new();
            for t in ts {
                match t {
                    Target::Local => keep.push(Target::Local),
                    Target::Remote(d) => self.send(d, Message::Input(InputMsg::Key { code, pressed: false })),
                    Target::LocalInjected => self.target_key(me, code, false),
                    Target::Dropped => {}
                }
            }
            if keep.is_empty() {
                keep.push(Target::Dropped);
            }
            self.keys.insert(code, keep);
        }
        let buttons: Vec<(MouseButton, Target)> = self.buttons.iter().map(|(b, t)| (*b, *t)).collect();
        for (button, t) in buttons {
            match t {
                Target::Local => continue,
                Target::Remote(d) => self.send(d, Message::Input(InputMsg::Button { button, pressed: false })),
                Target::LocalInjected | Target::Dropped => {}
            }
            self.buttons.insert(button, Target::Dropped);
        }
        self.scroll_target = None;
        // 转发表：补发抬起。
        let fwd: Vec<((DeviceId, HeldItem), DeviceId)> = self.forwarded.drain().collect();
        for ((o, item), dst) in fwd {
            self.press_routes.remove(&(o, item));
            self.send(dst, forwarded_release(self.admitted_boots[&o], item));
        }
        self.scroll_fwd.clear();
        // 目标端：为任何源注入的键和按钮全部抬起，停止重复。
        let origins: Vec<DeviceId> = self.held.keys().copied().collect();
        for o in origins {
            self.release_origin(o);
        }
        self.paused = true;
        self.emergency = Some(origin);
        if self.fresh_join {
            self.gap_cancel();
            self.island();
        }
        // 回到本机、显示光标：焦点在别处（或状态已经分裂）就在本机收回；已经在本机也再切一次 Local，
        // 让 backend 在任何情况下都恢复并显示光标。
        if self.holder != me {
            let at = self
                .exit_point
                .clone()
                .or_else(|| self.pointer.clone())
                .or_else(|| self.display_center());
            let epoch = self.epoch;
            self.become_holder(epoch, at);
        } else {
            self.unconfirmed_since = None;
            self.rejoin = false;
            self.local_mouse_hidden = false;
            self.out.push(Output::SetMode(CaptureMode::Local));
        }
        self.out.push(Output::Status(StatusEvent::EmergencyStop { origin }));
    }

    /// 本机主屏（系统的主显示器；没有标记时取第一块）的中央。
    fn primary_display_center(&self) -> Option<ScreenPos> {
        let d = self
            .displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| self.displays.first())?;
        Some(ScreenPos::new(
            ScreenId::new(self.me(), d.key.clone()),
            d.bounds.center(),
        ))
    }

    fn display_center(&self) -> Option<ScreenPos> {
        let d = self.displays.first()?;
        Some(ScreenPos::new(
            ScreenId::new(self.me(), d.key.clone()),
            d.bounds.center(),
        ))
    }

    /// 对端的手感档案。
    pub fn peer_feel(&self, peer: DeviceId) -> Option<&FeelProfile> {
        self.peers.get(&peer).map(|p| &p.feel)
    }

    /// 本机显示器。
    pub fn local_displays(&self) -> &[DisplayInfo] {
        &self.displays
    }

    /// 对端通告的显示器列表。
    pub fn peer_displays(&self, peer: DeviceId) -> Option<&[DisplayInfo]> {
        self.peers.get(&peer).map(|p| p.displays.as_slice())
    }

    /// Whether an authenticated group activity notification may be honoured.
    /// Display wake is a separate setting; network pacing also uses this gate.
    pub fn accepts_group_user_activity(&self, from: DeviceId) -> bool {
        !self.fully_paused && !self.paused && self.peers.get(&from).is_some_and(|peer| peer.connected)
    }

    /// macOS input targets already advance CGS idle through delivered input.
    /// This policy is also checked at Session conversion across focus changes.
    pub fn needs_session_idle_refresh(&self) -> bool {
        self.cfg.os != Os::MacOS || self.holder != self.me()
    }

    fn broadcast_group_activity(&mut self, now: Micros) {
        if self.fully_paused
            || self.paused
            || self
                .last_user_activity
                .is_some_and(|t| now.saturating_sub(t) < 1_000_000)
        {
            return;
        }
        self.last_user_activity = Some(now);
        let peers: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| p.connected)
            .map(|(id, p)| (*id, p.name.clone()))
            .collect();
        for (to, device_name) in peers {
            tracing::debug!(?to, %device_name, "sending user activity");
            // Same I0 message, admission and old-peer capability as physical input.
            self.send(to, Message::Control(ControlMsg::UserActivity));
        }
    }

    // Contact frames have their own early routing return. Account for activity
    // before that return, while retaining the same pause, capture and wake gates.
    fn record_local_activity(&mut self, ev: &CapturedEvent, now: Micros) {
        if !ev.physical || self.fully_paused || !self.capture_available {
            return;
        }
        let active = match ev.event {
            InputEvent::PointerDelta { dx, dy } | InputEvent::RawPointerDelta { dx, dy } => dx != 0. || dy != 0.,
            InputEvent::TouchpadSample(sample) => sample.valid() && sample.len != 0,
            InputEvent::TouchpadBoundary => false,
            _ => true,
        };
        if !active {
            return;
        }
        // Own input counts even when forwarded. Group idle refresh remains
        // separately controlled by sharing and wake_displays_on_input.
        if self
            .last_local_user_activity
            .is_none_or(|t| now.saturating_sub(t) >= 1_000_000)
        {
            self.last_local_user_activity = Some(now);
            self.out.push(Output::LocalUserActivity);
            if !self.paused
                && self.cfg.settings.wake_displays_on_input
                && (self.cfg.os != Os::MacOS || (!self.source_is_local(&ev.event) && self.holder != self.me()))
            {
                self.out.push(Output::ResetUserIdle);
            }
        }
        self.broadcast_group_activity(now);
    }

    /// 取走待执行的输出（按产生顺序）。
    pub fn drain_outputs(&mut self) -> Vec<Output> {
        self.refresh_windows_locks();
        self.sync_entry_protection();
        // 任何入口都可能改变焦点、按钮、游戏模式或设置：交出输出前统一同步拖尾状态。
        self.gap_sync();
        self.constrain_system_clip_outputs();
        self.trail_sync();
        std::mem::take(&mut self.out)
    }

    /// 下一次需要调用 [`Router::tick`] 的时间。
    pub fn next_deadline(&self) -> Option<Micros> {
        if self.fully_paused {
            return self
                .keyboard
                .deadline(self.keyboard_disabled() || self.mouse_disabled())
                .into_iter()
                .chain(self.emergency_deadline())
                .min();
        }
        let timeout = self.timeout_us();
        let mut d = self.sync_deadline();
        if let Some(t) = self
            .keyboard
            .deadline(self.keyboard_disabled() || self.mouse_disabled())
        {
            d = Some(d.map_or(t, |x| x.min(t)));
        }
        let mut take = |t: Micros| d = Some(d.map_or(t, |x| x.min(t)));
        if let Some(t) = self.unconfirmed_since {
            take(t + timeout);
        }
        if let Some(t) = self.emergency_deadline() {
            take(t);
        }
        if let Some(t) = self.caps_press.as_ref().and_then(caps::CapsPress::deadline) {
            take(t);
        }
        if let Some(t) = self.trail_deadline() {
            take(t);
        }
        if let Some(t) = self.dnd_deadline() {
            take(t);
        }
        d
    }

    /// 截获回调的快路径：立即决定吞掉还是放行；其余动作进入输出队列。
    pub fn on_local_event(&mut self, ev: &CapturedEvent, now: Micros) -> Disposition {
        if !ev.physical
            && self.cfg.os == Os::Windows
            && !self.fully_paused
            && self.capture_available
            && let InputEvent::Key { code, pressed: false } = ev.event
        {
            // Windows admits a third-party UP only for a matching native
            // press, even when synthetic DOWN forwarding is disabled. Retire
            // physical observations for every route (including suppressed
            // shortcuts); leave the targets intact for normal UP dispatch.
            self.physical_keys.remove(&code);
            self.pause_all_consumed.remove(&code);
            if code == KeyCode::ESCAPE {
                self.esc_down_at = None;
                self.escape_consumed = false;
            }
            self.keyboard.retire_modifier(code);
            self.gap_input.modifiers.remove(&(self.me(), code));
        }
        if let Some(disposition) = self.mouse_shortcut_event(ev, now) {
            return disposition;
        }
        self.local_rewrite = None;
        self.dnd.now = now;
        let decision_start = self.out.len();
        // Block the source before any local-cursor reveal, portal, gesture or
        // touch contact routing. Remote injected input never enters this gate.
        if self.mouse_disabled()
            && (ev.physical || self.cfg.os != Os::MacOS)
            && !self.fully_paused
            && !matches!(ev.event, InputEvent::Key { .. })
        {
            self.source_decision(&ev.event, Disposition::Swallow, decision_start);
            return Disposition::Swallow;
        }
        let local_mouse_woke = self.reveal_local_mouse(ev);
        if self.observe_emergency_event(ev, now) {
            self.source_decision(&ev.event, Disposition::Swallow, decision_start);
            return Disposition::Swallow;
        }
        if let Some(disposition) = self.keyboard_event(ev, now) {
            self.source_decision(&ev.event, disposition, decision_start);
            return disposition;
        }
        self.record_local_activity(ev, now);
        if let Some(disposition) = self.contacts_route(ev) {
            self.source_decision(&ev.event, disposition, decision_start);
            return disposition;
        }
        if self.fully_paused || !self.capture_available {
            self.keyboard.record_pass(ev, Disposition::Pass);
            self.source_decision(&ev.event, Disposition::Pass, decision_start);
            return Disposition::Pass;
        }
        // Backends discard Oink-injected echoes before this entry point.
        let active = match ev.event {
            InputEvent::PointerDelta { dx, dy } | InputEvent::RawPointerDelta { dx, dy } => dx != 0. || dy != 0.,
            _ => true,
        };
        self.local_click_event(ev, local_mouse_woke);
        let source_local = self.source_is_local(&ev.event);
        if ev.physical && active && !source_local {
            #[cfg(any(target_os = "macos", test))]
            if self.holder == self.me() {
                self.control_peer = None;
            }
            self.last_pointer_source = Some(self.me());
        }
        if let InputEvent::Key {
            code: KeyCode::APPLE_FN,
            pressed,
        } = ev.event
        {
            if !pressed {
                self.fn_sync_held = false;
            } else if !self.keys.contains_key(&KeyCode::APPLE_FN) {
                self.fn_sync_held = self.fn_mapping_enabled();
            }
        }
        self.cancel_fn_for_function_row();
        if let Some(disposition) = self.brightness_event(&ev.event) {
            self.source_decision(&ev.event, disposition, decision_start);
            return disposition;
        }
        // A real event still counts as user activity when gap travel drops it.
        // Reconciled modifiers and other synthetic input never enter that path.
        self.gap_sync();
        let gap_input = if self.fresh_join {
            // The gap belongs only to this independent mouse. Its keyboard
            // still has a real target, even between two physical displays.
            !matches!(ev.event, InputEvent::Key { .. })
        } else {
            !source_local
        };
        if gap_input && let Some(disposition) = self.gap_local_event(&ev.event) {
            self.source_decision(&ev.event, disposition, decision_start);
            return disposition;
        }
        if !source_local {
            self.fresh_join_local_input(ev);
        }
        if !source_local && self.holder == self.me() {
            let activity = match ev.event {
                InputEvent::PointerDelta { dx, dy } | InputEvent::RawPointerDelta { dx, dy } => dx != 0. || dy != 0.,
                _ => true,
            };
            if activity {
                self.last_pointer_source = Some(self.me());
            }
        }
        // 短暂断线时鼠标仍在移动不取消自动接回。主动按键或点击仍按原有岛规则处理。
        if !source_local
            && !matches!(
                ev.event,
                InputEvent::PointerDelta { .. } | InputEvent::RawPointerDelta { .. }
            )
        {
            self.rejoin = false;
        }
        // 用户在操作本机：迟到的 FocusEnter 不再把光标挪到进入点。
        if !source_local {
            self.enter_due = None;
        }
        let disposition = match ev.event {
            InputEvent::TouchpadSample(_) | InputEvent::TouchpadBoundary => Disposition::Pass,
            InputEvent::RawPointerDelta { dx, dy } => self.raw_motion(dx, dy),
            InputEvent::PointerDelta { dx, dy } => {
                if self.cfg.settings.mouse_mode != InputMode::Local && (!self.fresh_join || self.holder == self.me()) {
                    self.trail_motion(dx, dy, now);
                }
                self.local_motion(dx, dy, if local_mouse_woke { None } else { ev.cursor }, now)
            }
            InputEvent::Button { button, pressed } => {
                let result = self.local_button(button, pressed);
                if pressed && self.buttons.contains_key(&button) {
                    self.button_diagnostics.press(
                        self.me(),
                        button,
                        now,
                        Some(ButtonSourcePress {
                            physical: ev.physical,
                            event_time_us: ev.time_us,
                        }),
                    );
                }
                if pressed
                    && button == MouseButton::Left
                    && self.holder == self.me()
                    && let Some(at) = ev.cursor
                    && let Some(display) = self.displays.iter().find(|d| d.bounds.contains(at))
                {
                    self.dnd.press_origin = Some(ScreenPos::new(ScreenId::new(self.me(), &display.key), at));
                }
                result
            }
            InputEvent::Key { code, pressed } => {
                if code.is_volume() && pressed {
                    self.capture_volume_origin(ev);
                }
                let mut disposition = self
                    .caps_event(code, pressed, ev.physical, now)
                    .unwrap_or_else(|| self.local_key(code, pressed, now));
                if disposition == Disposition::Pass && self.cfg.os == Os::MacOS {
                    let repeat = pressed && self.local_mapped.contains_key(&code);
                    let mapped = if pressed {
                        let mapped = self
                            .local_mapped
                            .get(&code)
                            .copied()
                            .unwrap_or_else(|| self.map_key(self.me(), code));
                        self.local_mapped.insert(code, mapped);
                        mapped
                    } else {
                        self.local_mapped.remove(&code).unwrap_or(code)
                    };
                    // Two physical keys can produce the same logical key. Keep
                    // the native press until its last contributor releases it,
                    // including an identity key that is absent from the table.
                    let another = self
                        .local_mapped
                        .iter()
                        .any(|(physical, logical)| *physical != code && *logical == mapped);
                    if mapped == KeyCode::NONE || (another && (!pressed || !repeat)) {
                        disposition = Disposition::Swallow;
                    } else if mapped != code {
                        self.local_rewrite = Some(oink_foundation::input::LocalRewrite::Key { code: mapped, pressed });
                    }
                }
                disposition
            }
            InputEvent::Scroll {
                dx,
                dy,
                unit,
                phase,
                wheel_steps,
                inverted,
            } => self.local_scroll(ev.source, dx, dy, unit, phase, wheel_steps, inverted),
            InputEvent::Gesture(g) => self.local_gesture(ev.source, g),
        };
        let disposition = if local_mouse_woke && disposition == Disposition::Pass {
            self.replay_local_mouse_wake(ev)
        } else {
            disposition
        };
        self.keyboard.record_pass(ev, disposition);
        self.source_decision(&ev.event, disposition, decision_start);
        disposition
    }

    fn receive_message(&mut self, from: DeviceId, msg: Message, now: Micros) {
        self.dnd.now = now;
        if self.fully_paused || from == self.me() {
            return;
        }
        match msg {
            Message::Control(c) => self.on_control(from, c, now),
            Message::Input(i) | Message::TimedInput { input: i, .. } => self.on_input(from, from, 0, i, now),
            Message::Dnd(d) => self.on_dnd_msg(from, d),
        }
    }

    /// 定时器：心跳、超时检测、按键重复、滚动手势目标过期。
    pub fn tick(&mut self, now: Micros) {
        self.dnd.now = now;
        if self
            .keyboard
            .deadline(self.keyboard_disabled() || self.mouse_disabled())
            .is_some_and(|due| now >= due)
        {
            self.release_input_disables();
        }
        self.dnd_expire();
        if self.emergency_deadline().is_some_and(|deadline| now >= deadline) {
            self.esc_down_at = None;
            self.trigger_emergency();
        }
        if self.fully_paused {
            return;
        }
        if self.sync_deadline().is_some_and(|t| now >= t) {
            self.sync_seq += self.sync_step() - 1;
            self.send_state_sync();
            self.next_sync = Some(now + self.interval_us());
        }

        let timeout = self.timeout_us();
        // 焦点机一直没有确认移交（它的通告落后于本机）：只在本机收回焦点。
        if self.unconfirmed_since.is_some_and(|t| now >= t + timeout) {
            self.unconfirmed_since = None;
            let me = self.me();
            if self.holder != me {
                self.diagnostic_log(
                    line!(),
                    "focus holder never confirmed the handoff: taking focus back locally",
                    self.epoch,
                );
                tracing::warn!(holder = ?self.holder, epoch = self.epoch, "focus holder never confirmed the handoff: taking focus back locally");
                self.island();
                self.rejoin = true;
            }
        }

        self.caps_tick(now);
        self.trail_tick(now);
    }

    fn emergency_hold_us(&self) -> Micros {
        u64::from(self.cfg.settings.emergency_hold_ms) * 1000
    }

    // ================= 本机事件（源端） =================

    fn local_motion(&mut self, dx: f64, dy: f64, cursor: Option<Point>, now: Micros) -> Disposition {
        if self.cfg.settings.mouse_mode == InputMode::Local {
            if let Some(cursor) = cursor
                && let Some((key, bounds)) = self.locate(cursor)
            {
                let pos = ScreenPos::new(ScreenId::new(self.me(), key), bounds.clamp(cursor));
                self.local_cursor = Some(pos.clone());
                if self.has_pointer_focus() {
                    self.pointer = Some(pos);
                }
            }
            return Disposition::Pass;
        }
        if self.holder == self.me() && (dx != 0. || dy != 0.) {
            self.game.owner.remote_capture.local_motion();
        }
        let me = self.me();
        if self.game_mode().active && (!self.fresh_join || self.holder == me) {
            if self.holder == me && self.pointer_lock_escape_held() {
                if self.defer_system_clip_motion(dx, dy, cursor, now) {
                    return Disposition::Pass;
                }
                if let Some(actual) = cursor.and_then(|p| {
                    self.locate(p)
                        .map(|(key, bounds)| ScreenPos::new(ScreenId::new(me, key), bounds.clamp(p)))
                }) && self.escape_cursor_motion(me, &actual, (dx, dy), now)
                {
                    return Disposition::Swallow;
                }
            }
            return if self.holder == me {
                Disposition::Pass
            } else {
                Disposition::Swallow
            };
        }
        if self.holder != me && !self.fresh_join {
            let s = self.reference_per_native_unit();
            let (mx, my) = (dx * s, dy * s);
            self.send_motion(mx, my);
            return Disposition::Swallow;
        }
        if self.defer_system_clip_motion(dx, dy, cursor, now) {
            return Disposition::Pass;
        }
        if self.system_clip_local_motion(dx, dy, cursor, now) {
            return Disposition::Pass;
        }
        // An existing crossing must still reach gap_sync even if travel was disabled.
        if (self.gap.is_some() || self.layout.gap_topology().is_some_and(|t| t.settings().gap_travel))
            && let Some(from) = self.pointer.clone()
            && let Some(disposition) = self.gap_local_motion(&from, (dx, dy), cursor, now)
        {
            return disposition;
        }
        // 焦点在本机：光标由系统移动，路由只观察。注意在 macOS 上吞掉移动
        // 事件挡不住光标（系统在截获之前已经移动了光标），所以这里从不靠「吞掉」拦光标：
        // 移交时立即切到 `Remote`（解耦 + 停靠），需要把光标放到别处时注入 `MoveTo`。
        let Some(c) = cursor else {
            self.resistance = None;
            return Disposition::Pass;
        };
        let Some((key, bounds)) = self.locate(c) else {
            self.resistance = None;
            return Disposition::Pass;
        };
        let prev = self.pointer.clone();
        let cur = ScreenPos::new(ScreenId::new(me, key), bounds.clamp(c));
        self.pointer = Some(cur.clone());
        self.local_cursor = Some(cur.clone());
        // 1. 系统把光标移到了本机的另一块屏幕：按布局看这一步从原来的屏幕出发通往哪里。
        //    通往其他设备（布局里本机屏幕之间的排列与系统排列不同）→ 移交；否则尊重系统的跨屏。
        if let Some(prev) = prev.clone().filter(|p| p.screen != cur.screen && p.screen.device == me) {
            if let Some(dst) = self.layout.exit_through_edge(&prev, (dx, dy))
                && dst.screen.device != me
                && self.input_ready(dst.screen.device)
                && !self.leave_blocked()
            {
                // 系统已把光标移进本机另一块屏幕：光标不在外缘上，不经过阻力区。
                self.pointer = Some(prev);
                self.diagnostic_log(line!(), "local edge crossing: requesting handoff", self.epoch + 1);
                tracing::info!(origin = ?me, to = ?dst.screen.device, epoch = self.epoch + 1,
                    reason = "local pointer crossed display edge", "focus handoff requested");
                if let Some(d) = self.diagnostics.as_ref().filter(|d| d.enabled()) {
                    d.crossing_with_zone(
                        self.layout.clone(),
                        self.epoch + 1,
                        self.pointer.as_ref().unwrap(),
                        Point::new(dx, dy),
                        true,
                        false,
                        self.crossing_uses_zone(self.pointer.as_ref().unwrap(), (dx, dy), true),
                        &dst,
                        self.departure_evidence(self.pointer.as_ref().unwrap()),
                    );
                }
                self.hand_off(dst, self.trail_pointer());
                return Disposition::Swallow;
            }
            self.dnd_off_edge();
            return Disposition::Pass;
        }

        // Gap geometry owns edge decisions even when this step stayed on the
        // screen. The legacy edge band below would otherwise hand off one pixel
        // early (or at the inclusive left/top edge), skipping the entire gap.
        // Keep OS cursor tracking above, including completed same-device moves;
        // held buttons and native drags still take the stitching path below.
        if self.gap_allowed() && !self.hidden_entry(me, &cur.screen.display) {
            self.retain_resistance(&cur, me, (dx, dy));
            self.dnd_off_edge();
            return Disposition::Pass;
        }
        self.retain_resistance(&cur, me, (dx, dy));

        // 2. 光标停在系统排列的屏幕外缘（系统挡住了，`cursor` 是处理这个事件之后的位置）且继续向外移动。
        let c = cur.local;
        let at_edge = (dx > 0.0 && c.x >= bounds.right() - EDGE_UNITS)
            || (dx < 0.0 && c.x < bounds.x + EDGE_UNITS)
            || (dy > 0.0 && c.y >= bounds.bottom() - EDGE_UNITS)
            || (dy < 0.0 && c.y < bounds.y + EDGE_UNITS);
        if !at_edge {
            self.button_diagnostics.end_episode();
            if !self.dnd_follow_edge(me, &cur, (dx, dy)) {
                self.dnd_off_edge();
            }
            return Disposition::Pass;
        }
        // Native cursor coordinates already include this frame's on-screen
        // movement. Preserve the normal component as edge pressure, but do not
        // replay completed tangential travel after entering the target.
        // An OS/display placement can invalidate the cache; only subtract a
        // measured advance when it agrees with this delta after native clipping.
        let delta = prev
            .as_ref()
            .filter(|p| p.screen == cur.screen)
            .filter(|p| {
                let predicted = bounds.clamp(Point::new(p.local.x + dx, p.local.y + dy));
                (predicted.x - c.x).abs() <= EDGE_UNITS && (predicted.y - c.y).abs() <= EDGE_UNITS
            })
            .map_or((dx, dy), |p| {
                let pressure_x =
                    (dx > 0. && c.x >= bounds.right() - EDGE_UNITS) || (dx < 0. && c.x < bounds.x + EDGE_UNITS);
                let pressure_y =
                    (dy > 0. && c.y >= bounds.bottom() - EDGE_UNITS) || (dy < 0. && c.y < bounds.y + EDGE_UNITS);
                (
                    if pressure_x { dx } else { dx - (c.x - p.local.x) },
                    if pressure_y { dy } else { dy - (c.y - p.local.y) },
                )
            });
        let Some(dst) = self.layout.exit_through_edge(&cur, delta) else {
            // At a corner, a tangent to the probed edge is also outward at the
            // perpendicular edge. That wall must not retire the native offer:
            // unprobing revokes its deferred data, and recovery would require a
            // new native DragEnter rather than the ongoing DragOver callbacks.
            if self.dnd_follow_edge(me, &cur, (dx, dy)) {
                return Disposition::Pass;
            }
            self.diagnostic(DecisionKind::Refused, DecisionReason::NoTarget, Some(&cur));
            self.dnd_off_edge();
            return Disposition::Pass;
        };
        if dst.screen.device == me {
            self.dnd_off_edge();
            // 布局里这条边通往本机的另一块屏幕，而系统排列在这里是墙：把光标放过去（macOS 上是 warp）。
            if self.handoff_blocked() {
                return Disposition::Pass;
            }
            self.out.push(Output::Inject(InjectEvent::MoveTo { pos: dst.local }));
            self.pointer = Some(dst);
            return Disposition::Swallow;
        }
        if !self.input_ready(dst.screen.device) || self.leave_blocked() {
            self.diagnostic(DecisionKind::Refused, self.refusal_reason(), Some(&dst));
            self.resistance = None;
            if self.handoff_blocked() {
                // 拖动中推边：有系统拖拽就接住它交过去。
                let at = cur.local;
                self.dnd_push(me, &cur, dst, delta, at);
            } else {
                self.dnd_off_edge();
            }
            return Disposition::Pass;
        }
        if !self.push_resistance(me, &cur, prev.as_ref(), &dst, (dx, dy), now) {
            self.diagnostic(DecisionKind::Refused, DecisionReason::Resistance, Some(&dst));
            return Disposition::Pass;
        }
        self.diagnostic_log(line!(), "local edge crossing: requesting handoff", self.epoch + 1);
        tracing::info!(origin = ?me, to = ?dst.screen.device, epoch = self.epoch + 1,
            reason = "local pointer crossed edge", "focus handoff requested");
        if let Some(d) = self.diagnostics.as_ref().filter(|d| d.enabled()) {
            d.crossing_with_zone(
                self.layout.clone(),
                self.epoch + 1,
                &cur,
                Point::new(delta.0, delta.1),
                true,
                false,
                self.crossing_uses_zone(&cur, delta, true),
                &dst,
                self.departure_evidence(&cur),
            );
        }
        self.hand_off(dst, self.trail_pointer());
        Disposition::Swallow
    }

    fn local_button(&mut self, button: MouseButton, pressed: bool) -> Disposition {
        if self.fresh_join && self.local_click_reserved() {
            self.local_click_drag_edge(None);
        }
        tracing::debug!(?button, pressed, held_target = ?self.buttons.get(&button), current_target = ?self.current_target(), "button trace: local routing");
        if pressed && self.cfg.settings.button_handoff == ButtonHandoff::Block {
            self.resistance = None;
        }
        if pressed {
            // 按钮没有自动重复：已按下的按钮再次按下，说明上一次的抬起丢了（截获中断期间）。
            if !self.mouse_local() {
                self.dnd_local_press();
            }
            // 先按记录的目标补发抬起，再当作新的按下。
            if let Some(old) = self.buttons.remove(&button) {
                tracing::warn!(?button, ?old, "button pressed again without release: releasing first");
                self.release_local_button(button, old);
            }
            let t = self.mouse_target();
            self.buttons.insert(button, t);
            if button == MouseButton::Left && t == Target::Local {
                self.dnd.press_origin = self.pointer.clone();
            }
            if let Target::Remote(d) = t {
                self.send(d, Message::Input(InputMsg::Button { button, pressed }));
                return Disposition::Swallow;
            }
            Disposition::Pass
        } else {
            self.button_diagnostics.release(self.me(), button);
            if button == MouseButton::Left {
                let me = self.me();
                if self.dnd_original_up(me) {
                    self.buttons.remove(&button);
                    return Disposition::Swallow;
                }
                self.dnd_left_released(me);
            }
            match self.buttons.remove(&button) {
                None => Disposition::Pass,
                Some(t) => disposition_for(self.release_local_button(button, t)),
            }
        }
    }

    /// 源端：把按钮的抬起发往按下时的目标。返回是否应放行给本机。
    fn release_local_button(&mut self, button: MouseButton, t: Target) -> bool {
        self.button_diagnostics.release(self.me(), button);
        tracing::debug!(?button, target = ?t, "button trace: releasing toward recorded target");
        match t {
            Target::Local => true,
            Target::Remote(d) => {
                self.send(d, Message::Input(InputMsg::Button { button, pressed: false }));
                false
            }
            Target::LocalInjected => {
                // 拖拽回到本机时由 Oink 注入的按下：注入抬起。
                let me = self.me();
                self.target_button(me, button, false);
                false
            }
            Target::Dropped => false,
        }
    }

    /// Diagnostic metadata from existing routing state; no key identity crosses the recorder boundary.
    pub fn diagnostic_key_state(&self, code: KeyCode, pressed: bool) -> (bool, u16) {
        let repeat = pressed && self.cfg.capture_reports_key_repeat && self.keys.contains_key(&code);
        let mut mask = 0;
        for modifier in self.keys.keys().filter(|key| key.is_modifier()) {
            mask |= 1u16 << (modifier.usage() - 0xe0);
        }
        (repeat, mask)
    }

    fn local_key(&mut self, code: KeyCode, pressed: bool, _now: Micros) -> Disposition {
        if pressed {
            if let Some(ts) = self.keys.get(&code) {
                if self.cfg.capture_reports_key_repeat {
                    // 系统的自动重复：重复只在源机产生，发往远端的照原样转发。
                    let ts = ts.clone();
                    self.forward_key_repeat(code, &ts);
                    return disposition_for(ts.contains(&Target::Local));
                }
                // 截获不上报自动重复：这是新的一次按下，上一次的抬起丢了。先补发抬起。
                tracing::warn!("key pressed again without release: releasing first");
                if let Some(ts) = self.keys.remove(&code) {
                    self.release_local_key(code, ts);
                }
            }
            if code == KeyCode::ESCAPE
                && (self.holder == self.me() || self.dnd_drop_released())
                && self.dnd_escape(self.cfg.device)
            {
                // Consume both edges: before release this cancels the drag;
                // after release it protects its pending native completion.
                self.keys.insert(code, vec![Target::Dropped]);
                return Disposition::Swallow;
            }
            if let Some(action) = self
                .hotkeys
                .matching(code, Mods::held(self.keys.keys().copied()))
                .filter(|action| *action != "pause_all")
                .filter(|action| {
                    *action != "lock_remote_windows"
                        || code != KeyCode::keyboard(0x0f)
                        || Mods::held(self.keys.keys().copied()) != Mods::META
                })
                .filter(|action| *action != "lock_remote_windows" || self.windows_lock_target().is_some())
            {
                // 全局快捷键：这个键不交给任何设备，它的重复与抬起也吞掉（`Dropped`）；已经交出去的
                // 修饰键照常在原目标抬起，不会卡键。
                let action = action.to_string();
                tracing::info!(%action, "hotkey pressed");
                self.keys.insert(code, vec![Target::Dropped]);
                self.key_repeats.remove(&code);
                // Capture the focus/epoch at the physical key press, before later
                // input or an ordinary-thread hotkey dispatcher can change it.
                if action == "lock_remote_windows" {
                    self.request_windows_lock(self.windows_lock_target().expect("matched supported Windows target"));
                } else {
                    self.mask_menu_keys();
                }
                if action == "lock_focus" {
                    self.toggle_locked();
                }
                self.out.push(Output::Status(StatusEvent::Hotkey { action }));
                return Disposition::Swallow;
            }
            let mut t = if self.keyboard_local() {
                Target::Local
            } else {
                self.current_target()
            };
            let (device, os) = match t {
                Target::Remote(d) => (d, self.peers.get(&d).map_or(Os::Other, |p| p.os)),
                _ => (self.me(), self.cfg.os),
            };
            let mapped = self
                .input_transforms
                .get(&self.me())
                .map_or(code, |t| t.resolve(device, os.as_str()).keyboard.map(code));
            // Windows 10 19045: swallowing Num Lock can change subsequent
            // keypad VKs while the foreground toggle remains unchanged. Pass
            // the original press even with an unrelated local transform. The
            // normal ledger pairs repeats/UP across focus and settings changes.
            // Hotkeys above and explicit remaps (including None) still win.
            if code == NUM_LOCK && mapped == code && self.cfg.os == Os::Windows {
                self.keys.insert(code, vec![Target::Local]);
                return Disposition::Pass;
            }
            if mapped == KeyCode::NONE
                && !(t == Target::Local
                    && self.cfg.os == Os::MacOS
                    && oink_foundation::input_transform::mac_local_key_hint(code).is_some())
            {
                self.keys.insert(code, vec![Target::Dropped]);
                return Disposition::Swallow;
            }
            if t == Target::Local
                && !self.keyboard_local()
                && code.is_volume()
                && let Some(exit) = self.active_volume_exit()
            {
                self.begin_volume(self.me(), code, exit);
                t = Target::LocalInjected;
            }
            // Windows hooks cannot modify native events. Queue every keyboard
            // event in the transformed local sequence, including identity keys:
            // letting an ordinary key pass could overtake its injected modifier.
            // A native modifier overlapping an injected one also needs its
            // own reference so either device can be the first to release it.
            if t == Target::Local
                && self.cfg.os == Os::Windows
                && ((code.is_modifier() && self.key_refs.contains_key(&code))
                    || !self.resolved_transform(self.me()).keyboard.table.is_empty()
                    || self.local_caps_mapping())
            {
                self.target_key(self.me(), code, true);
                t = Target::LocalInjected;
            }
            self.keys.insert(code, vec![t]);
            self.key_repeats.remove(&code);
            if let Target::Remote(d) = t {
                if let Some(action) = crate::input::VolumeKey::from_code(code)
                    && let Some(origin) = self.local_volume_origin
                {
                    self.send(d, Message::Input(InputMsg::VolumeKeyOrigin { action, origin }));
                }
                self.send(d, Message::Input(InputMsg::Key { code, pressed }));
                return Disposition::Swallow;
            }
            if t == Target::Local {
                self.volume_decision(self.me(), code, None, false);
            }
            disposition_for(t == Target::Local)
        } else {
            // 没见过按下（路由启动前按下的）：交给本机。
            let Some(ts) = self.keys.remove(&code) else {
                return Disposition::Pass;
            };
            disposition_for(self.release_local_key(code, ts))
        }
    }

    /// 源端：把键的抬起发往按下时记录的所有目标。返回是否应放行给本机。
    fn release_local_key(&mut self, code: KeyCode, targets: Vec<Target>) -> bool {
        self.key_repeats.remove(&code);
        let mut pass = false;
        for t in targets {
            match t {
                Target::Local => pass = true,
                Target::LocalInjected => self.target_key(self.me(), code, false),
                Target::Remote(d) => self.send(d, Message::Input(InputMsg::Key { code, pressed: false })),
                Target::Dropped => {}
            }
        }
        pass
    }

    /// 源端：系统对按着的键产生了一次自动重复。发往远端的键发 `KeyRepeat`（带序号，目标端据此去重）；
    /// 修饰键、Caps Lock 不转发重复（目标系统自己也不会重复它们）。
    fn forward_key_repeat(&mut self, code: KeyCode, targets: &[Target]) {
        if !repeatable(code) {
            return;
        }
        if targets.contains(&Target::LocalInjected) {
            if self.send_volume(self.me(), code, true, true) {
                // Physical volume shortcut already owns this sequence.
            } else if let Some(mapped) = self.held.get(&self.me()).and_then(|h| h.keys.get(&code)).copied()
                && repeatable(mapped)
            {
                self.out
                    .push(Output::Inject(self.native_key_event(self.me(), mapped, true)));
            }
        }
        let remote: Vec<DeviceId> = targets
            .iter()
            .filter_map(|t| match t {
                Target::Remote(d) => Some(*d),
                _ => None,
            })
            .collect();
        let n = self.key_repeats.entry(code).or_insert(0);
        *n += 1;
        let n = *n;
        for d in remote {
            self.send(d, Message::Input(InputMsg::KeyRepeat { code, n }));
        }
    }

    #[allow(clippy::too_many_arguments)] // Captured scroll fields.
    fn local_scroll(
        &mut self,
        source: SourceKind,
        dx: f64,
        dy: f64,
        unit: ScrollUnit,
        phase: ScrollPhase,
        wheel_steps: Option<Point>,
        inverted: Option<bool>,
    ) -> Disposition {
        // A focus change poisons the whole remaining finger/momentum sequence.
        // Unphased wheel steps are independent and do not reset a trackpad pan.
        let destination = if source == SourceKind::Touchpad
            && !self.cfg.settings.forward_gestures
            && matches!(self.mouse_target(), Target::Remote(_))
        {
            Target::Dropped
        } else {
            self.mouse_target()
        };
        let target = match phase {
            ScrollPhase::None => destination,
            ScrollPhase::Began => {
                let target = destination;
                if self.scroll_target.is_none_or(|r| r.target != target) {
                    self.scroll_target = Some(ScrollRoute::new(target));
                }
                target
            }
            _ => self.scroll_target.map_or(Target::Dropped, |r| r.target),
        };
        if self.scroll_target.as_mut().is_some_and(|r| r.phase(phase)) {
            self.scroll_target = None;
        }
        let d = match target {
            Target::Remote(d) => d,
            Target::Local => {
                if source == SourceKind::Mouse
                    && phase == ScrollPhase::None
                    && self.resolved_transform(self.me()).reverse_wheel
                {
                    if self.cfg.os == Os::MacOS {
                        self.local_rewrite = Some(oink_foundation::input::LocalRewrite::ReverseWheel);
                    } else if self.cfg.os == Os::Windows {
                        self.out.push(Output::Inject(InjectEvent::Scroll {
                            dx: -dx,
                            dy: -dy,
                            unit,
                            phase,
                            inverted: None,
                        }));
                        return Disposition::Swallow;
                    }
                }
                return Disposition::Pass;
            }
            Target::LocalInjected | Target::Dropped => return Disposition::Swallow,
        };
        let (k, amount) = match unit {
            ScrollUnit::Pixel if self.peers.get(&d).is_some_and(|p| p.scroll_pixels) => (1.0, ScrollAmount::Pixels),
            ScrollUnit::Pixel => (LEGACY_SCROLL_REFERENCE_PER_PIXEL, ScrollAmount::Reference),
            ScrollUnit::Line => (self.feel.wheel_lines_per_notch.unwrap_or(1.0), ScrollAmount::Lines),
        };
        let wheel_steps = (!self.cfg.settings.forward_wheel_by_lines
            && source == SourceKind::Mouse
            && phase == ScrollPhase::None
            && unit == ScrollUnit::Line)
            .then(|| wheel_steps.unwrap_or(Point::new(dx, dy)));
        self.send(
            d,
            Message::Input(InputMsg::Scroll {
                source,
                dx: dx * k,
                dy: dy * k,
                unit: amount,
                phase,
                wheel_steps,
                inverted,
            }),
        );
        Disposition::Swallow
    }

    /// 本机触摸板手势：一次手势从开始到结束发往开始时的目标（独立于滚动的焦点离开丢弃规则）。
    fn local_gesture(&mut self, source: SourceKind, gesture: Gesture) -> Disposition {
        let target = match self.gesture_lock {
            Some(t) if !gesture.starts() => t,
            _ if !self.cfg.settings.forward_gestures && matches!(self.mouse_target(), Target::Remote(_)) => {
                Target::Dropped
            }
            _ => self.mouse_target(),
        };
        self.gesture_lock = (!gesture.ends()).then_some(target);
        self.source_gesture = (!gesture.ends()).then_some(gesture);
        match target {
            Target::Local => Disposition::Pass,
            Target::Remote(d) => {
                if self.cfg.settings.forward_gestures {
                    self.send(d, Message::Input(InputMsg::Gesture { source, gesture }));
                }
                // 关闭转发时照样吞掉：焦点在其他设备上，本机不响应手势（开关之前的行为）。
                Disposition::Swallow
            }
            Target::LocalInjected | Target::Dropped => Disposition::Swallow,
        }
    }

    // ================= 对端消息 =================

    fn on_control(&mut self, from: DeviceId, msg: ControlMsg, now: Micros) {
        let pointer_shortcut = matches!(&msg, ControlMsg::MovePointerEnter { .. });
        match msg {
            ControlMsg::LocalClick {
                epoch,
                holder,
                scope,
                phase,
            } => self.local_click_receive(from, epoch, holder, scope, phase),
            ControlMsg::UserActivity => {
                if let Some(peer) = self.peers.get(&from) {
                    let respond = self.accepts_group_user_activity(from) && self.cfg.settings.wake_displays_on_input;
                    tracing::debug!(?from, device_name = %peer.name, respond, "received user activity");
                    if respond {
                        self.out.push(Output::UserActivity {
                            from,
                            device_name: peer.name.clone(),
                        });
                        if self.needs_session_idle_refresh() {
                            self.out.push(Output::ResetUserIdle);
                        }
                    }
                }
            }
            ControlMsg::CursorTrail { active } => self.trail_msg(from, active),
            m @ ControlMsg::CursorTrailHandoff { .. } => self.trail_receive(from, m, now),
            // Consumed by the input module's adapter (it becomes the peer's
            // `sharing` flag when the pair attaches); the router itself does not act on it.
            ControlMsg::InputCapability { .. }
            | ControlMsg::UnlockQuery { .. }
            | ControlMsg::UnlockReply { .. }
            | ControlMsg::SyncUnlock { .. }
            | ControlMsg::LockFence { .. }
            | ControlMsg::LockAck { .. }
            | ControlMsg::SyncLock { .. } => {}
            ControlMsg::Feel { profile } => {
                if let Some(p) = self.peers.get_mut(&from) {
                    p.feel = profile;
                }
            }
            ControlMsg::MovePointerEnter {
                epoch,
                display,
                pos,
                scope,
                pointer_source,
            }
            | ControlMsg::FocusEnter {
                epoch,
                display,
                pos,
                scope,
                pointer_source,
            } => {
                self.diagnostic_log(line!(), "cursor latency: FocusEnter received", epoch);
                tracing::debug!(target: "oink_cursor_timing", diagnostic = true, epoch, ?from, ?pos, "cursor latency: FocusEnter received");
                let me = self.me();
                // Gossip may restore our retained pin before the reliable
                // enter carrying this same admitted handoff arrives.
                let late = self.enter_due == Some(epoch)
                    && (epoch, me) == (self.epoch, self.claim)
                    && self.holder == me
                    && !self.paused;
                if self.layout.source_requires_target(me) || (!pointer_shortcut && self.hidden_entry(me, &display)) {
                    self.send_focus_state(from);
                    self.dnd_focus_enter_ignored(from, epoch, "target excluded by layout policy");
                    return;
                }
                if self.locked() && !late {
                    self.send_focus_state(from);
                    self.dnd_focus_enter_ignored(from, epoch, "focus locked");
                    return;
                }
                if !self.scope_allows(scope.as_ref(), me) {
                    self.diagnostic_log(line!(), "ignoring FocusEnter from a previous routing instance", epoch);
                    self.diagnostic(DecisionKind::Refused, DecisionReason::PreviousInstance, None);
                    self.on_focus_state(from, epoch, me, scope, now);
                    self.dnd_focus_enter_ignored(from, epoch, "previous routing session");
                    return;
                }
                // 本机已从别的设备的通告得知这次移交、接过了焦点，交出方的 FocusEnter 现在才到：照常进入。
                if late {
                    self.diagnostic_log(
                        line!(),
                        "FocusEnter arrived after another device announced this handoff: entering now",
                        epoch,
                    );
                    tracing::info!(
                        ?from,
                        epoch,
                        "FocusEnter arrived after another device announced this handoff: entering now"
                    );
                } else if !claim_newer((epoch, me), (self.epoch, self.claim)) {
                    if (epoch, me) != (self.epoch, self.claim) {
                        // 发送方以为本机接过了焦点，而本机已知更新的焦点（epoch 分叉）：告诉它，它随之改正。
                        tracing::info!(
                            epoch,
                            known = self.epoch,
                            ?from,
                            "ignoring stale FocusEnter; sending our focus back"
                        );
                        self.send_focus_state(from);
                    }
                    self.diagnostic_log(line!(), "ignoring stale or already known FocusEnter", epoch);
                    self.diagnostic(DecisionKind::Refused, DecisionReason::Stale, None);
                    self.dnd_focus_enter_ignored(from, epoch, "stale or already known");
                    return;
                }
                if self.paused {
                    self.diagnostic_log(line!(), "sharing paused: ignoring FocusEnter", epoch);
                    tracing::info!(?from, "sharing paused: ignoring FocusEnter");
                    self.diagnostic(DecisionKind::Refused, DecisionReason::Paused, None);
                    self.dnd_focus_enter_ignored(from, epoch, "sharing paused");
                    // 发送方随之把本机当作离线、在它那里收回焦点。
                    self.send_focus_state(from);
                    return;
                }
                self.diagnostic_state("entry_before_clamp");
                let pos = match self.displays.iter().find(|d| d.key == display) {
                    Some(d) => d.bounds.clamp(pos),
                    None => pos,
                };
                let at = ScreenPos::new(ScreenId::new(self.me(), display), pos);
                self.diagnostic(DecisionKind::FocusAccepted, DecisionReason::Accepted, Some(&at));
                let focus_changed = self.epoch != epoch || self.claim != me || self.holder != me;
                if self.fresh_join {
                    self.local_click_cancel_own();
                }
                self.claim = me;
                self.focus_scope = scope;
                self.focus_joined = true;
                self.fresh_join = false;
                // Motion may have arrived after gossip but before this reliable enter.
                let source = if late {
                    self.last_pointer_source.or(pointer_source)
                } else {
                    pointer_source
                };
                self.become_holder(epoch, Some(at.clone()));
                if focus_changed {
                    if pointer_shortcut {
                        // Other sources reject unconfirmed claims naming hidden devices.
                        // Only the accepted target can announce this explicit entry.
                        let peers: Vec<_> = self
                            .peers
                            .iter()
                            .filter(|(_, p)| p.connected)
                            .map(|(id, _)| *id)
                            .collect();
                        for peer in peers {
                            self.send_focus_state(peer);
                        }
                    } else {
                        self.send_focus_state(from);
                    }
                }
                self.diagnostic_state("entry_applied");
                self.last_pointer_source = source;
                #[cfg(any(target_os = "macos", test))]
                {
                    self.control_peer = source.filter(|p| *p != me);
                }
                self.trail_focus_entered(from, epoch, &at, now);
                // 带着拖拽进来的：光标放好之后发起本地拖拽。
                self.dnd_focus_entered(from, epoch, at.local);
            }
            ControlMsg::FocusState {
                lock_state,
                epoch,
                holder,
                scope,
                session,
            } => {
                let mut replaced = false;
                if let Some(p) = self.peers.get_mut(&from) {
                    if let Some(session) = session {
                        if p.retired_sessions.contains(&session) {
                            return; // Delayed gossip from an incarnation already replaced.
                        }
                        if let Some(previous) = p.session.filter(|previous| *previous != session) {
                            p.retired_sessions.insert(previous);
                            replaced = true;
                        }
                    }
                    p.session = session;
                    p.focus_ready = true;
                }
                if replaced {
                    // A sleep cycle can leave the stream alive. Retire its old
                    // presses and drag votes just as a detach would, without
                    // throwing away the live link's negotiated capabilities.
                    self.peer_lost(from);
                    self.local_click_reset_peer(from);
                }
                if !self.can_follow(self.focus_scope.as_ref(), self.claim) {
                    if self.holder != self.me() {
                        self.diagnostic_log(
                            line!(),
                            "focus belongs to a previous routing session: staying local",
                            self.epoch,
                        );
                        tracing::info!(
                            ?from,
                            epoch = self.epoch,
                            "focus belongs to a previous routing session: staying local"
                        );
                    }
                    self.island();
                    self.rejoin = false;
                }
                if let Some(state) = lock_state {
                    self.receive_focus_lock(state);
                }
                self.on_focus_state(from, epoch, holder, scope, now);
                self.validate_focus_lock_session();
            }
            ControlMsg::FocusResume { epoch, holder, scope } => {
                self.receive_focus_resume(from, epoch, holder, scope);
            }
            ControlMsg::GameMode {
                epoch,
                generation,
                mode,
                detected,
                active,
                cursor_hiding_cause_available,
            } => {
                self.receive_game_state(
                    from,
                    epoch,
                    generation,
                    mode,
                    detected,
                    active,
                    cursor_hiding_cause_available,
                );
            }
            ControlMsg::LockRemoteWindows(request) => self.receive_windows_lock(from, request),
            ControlMsg::MovePointer { epoch, target } => {
                if self.holder == self.me() && self.epoch == epoch && self.group_focus_status().participating {
                    let _ = self.move_pointer_to(target);
                }
            }
            ControlMsg::FocusLock { state } => self.receive_focus_lock(state),
            ControlMsg::EntryProtection { state } => self.receive_entry_protection(from, state),
            ControlMsg::LockEscape { held } => {
                if held != self.lock_escape_sources.contains(&from) {
                    self.lock_escape_changed();
                }
                if held {
                    self.lock_escape_sources.insert(from);
                } else {
                    self.lock_escape_sources.remove(&from);
                }
            }
            ControlMsg::SetFocusLock { epoch, locked, target } => {
                if self.holder == self.me()
                    && self.group_focus_status().participating
                    && (epoch == self.epoch
                        || self
                            .focus_lock
                            .as_ref()
                            .is_some_and(|s| s.locked && s.holder == self.me() && s.epoch == epoch))
                {
                    if let Some(target) = target {
                        if locked == Some(true) {
                            let _ = self.lock_focus_to(target);
                        }
                    } else {
                        self.change_focus_lock(locked);
                    }
                }
            }
            ControlMsg::SetGameMode { epoch, mode } => {
                if self.holder == self.me() && self.epoch == epoch && !self.paused {
                    self.set_game_mode(mode);
                }
            }
        }
    }

    /// 对端通告的焦点（变化时立即发送，周期修复由网络心跳每 2 s 携带）。
    fn on_focus_state(&mut self, from: DeviceId, epoch: u64, holder: DeviceId, scope: Option<FocusScope>, now: Micros) {
        if self.layout.source_requires_target(holder) || (from != holder && self.hidden_device(holder)) {
            return;
        }
        if self.local_click_preparing(epoch, holder) {
            return;
        }
        let theirs = (epoch, holder);
        let mine = (self.epoch, self.claim);
        if claim_newer(theirs, mine) {
            if let Some(pinned) = self.locked_device() {
                if pinned == self.me() && self.holder == self.me() {
                    self.renew_focus_lock(epoch);
                    return;
                }
                if holder != pinned || from != pinned {
                    // Let the holder serialize the conflict instead of echoing
                    // stale focus claims between two non-authoritative sources.
                    self.send(
                        pinned,
                        Message::Control(ControlMsg::FocusState {
                            epoch,
                            holder,
                            scope,
                            session: Some(self.session),
                            lock_state: self.focus_lock.clone(),
                        }),
                    );
                    return;
                }
            }
            self.focus_scope = scope;
            self.adopt_claim(epoch, holder);
            if self.holder == self.me()
                && holder == self.me()
                && self.scope_allows(self.focus_scope.as_ref(), holder)
                && !self.paused
            {
                self.send_focus_state(from);
            }
            return;
        }
        if theirs == mine {
            if self.pending_focus_entry.as_ref().is_some_and(|(peer, message)| {
                *peer == from
                    && holder == from
                    && matches!(
                        message,
                        ControlMsg::FocusEnter { epoch: pending_epoch, .. }
                            | ControlMsg::MovePointerEnter { epoch: pending_epoch, .. }
                            if *pending_epoch == epoch
                    )
            }) {
                self.pending_focus_entry = None;
            }
            // A later proof for the same claim may admit this incarnation.
            if (!self.focus_joined
                || (self.fresh_join && !self.paused && self.holder != holder && self.input_ready(holder)))
                && scope.is_some()
                && self.can_follow(scope.as_ref(), holder)
            {
                self.focus_scope = scope;
                self.adopt_claim(epoch, holder);
                return;
            }
            let me = self.me();
            if self.holder == from {
                // 焦点机确认了。
                self.unconfirmed_since = None;
            } else if self.rejoin
                && self.holder == me
                && self.claim == from
                && !self.paused
                && self.input_ready(from)
                && self.scope_allows(self.focus_scope.as_ref(), from)
            {
                // 焦点机恢复了、仍持有焦点，断线期间未主动点击或按键。
                self.diagnostic_log(line!(), "focus holder is back and still holds focus: rejoining", epoch);
                tracing::info!(?from, epoch, "focus holder is back and still holds focus: rejoining");
                self.follow_focus(epoch, from);
            }
            return;
        }
        if !claim_newer(mine, theirs) {
            // 无从比较（两边都还没有发生过移交，各自是岛）：各自保持。
            return;
        }
        // 对方落后（没收到某次移交），或同一 epoch 的另一种说法输给了本机的：把本机的告诉它。
        self.send_focus_state(from);
        if self.holder == from && from != self.me() {
            // 本机以为焦点在它那里，它却不这么认为：它收到上面的通告后会接过焦点；
            // 超过心跳超时仍未确认就在本机收回（`tick`）。
            self.unconfirmed_since.get_or_insert(now);
        }
    }

    /// 采纳更新的组内焦点 `(epoch, holder)`。
    fn adopt_claim(&mut self, epoch: u64, holder: DeviceId) {
        self.diagnostic_log(line!(), "adopting focus claim", epoch);
        let me = self.me();
        self.claim = holder;
        let admitted = self.can_follow(self.focus_scope.as_ref(), holder);
        if admitted {
            self.focus_joined = true;
            // A scoped claim naming us proves a real incoming handoff even
            // when a third member's gossip overtook its reliable entry.
            if self.fresh_join && holder == me && !self.paused {
                self.local_click_cancel_own();
                self.fresh_join = false;
            }
        } else {
            self.diagnostic_log(
                line!(),
                "historical focus learned without joining: routing session differs",
                epoch,
            );
            tracing::info!(
                epoch,
                ?holder,
                "historical focus learned without joining: routing session differs"
            );
        }
        if !admitted || holder == me || self.paused || !self.input_ready(holder) {
            // 焦点在本机；或本机暂停中、焦点机不可达（岛）：焦点留在本机，只记下组内的焦点。
            if self.holder == me {
                self.last_pointer_source = None;
                #[cfg(any(target_os = "macos", test))]
                {
                    self.control_peer = None;
                }
                self.epoch = epoch;
                self.unconfirmed_since = None;
                self.push_focus_status();
            } else if self.fresh_join {
                self.follow_focus(epoch, me);
            } else {
                let at = self.exit_point.clone().or_else(|| self.pointer.clone());
                self.become_holder(epoch, at);
            }
            // 焦点机只是暂时不可达：它恢复后可以重新加入。
            self.rejoin = admitted && holder != me && !self.paused;
            // 通告说本机是这次移交的焦点机：交出方的 FocusEnter 可能还在路上（它带着进入点、拖拽）。
            self.enter_due = (admitted && holder == me && !self.paused).then_some(epoch);
        } else {
            self.follow_focus(epoch, holder);
        }
    }

    fn on_input(&mut self, from: DeviceId, origin: DeviceId, hops: u8, msg: InputMsg, now: Micros) {
        if !self.admitted_boots.contains_key(&origin) {
            return;
        }
        self.gap_sync();
        if self.gap_remote_event(from, origin, &msg) {
            return;
        }
        let me = self.me();
        if let InputMsg::Volume {
            route,
            press_id,
            code,
            pressed,
            repeat,
            modifiers,
        } = msg
        {
            if code.is_volume()
                && press_id > 0
                && hops == 0
                && route.target == self.cfg.boot
                && self.admitted_boots.get(&origin) == Some(&route.source)
                && (!self.paused || !pressed)
            {
                self.out.push(Output::ExitVolumeKey {
                    source: route.source,
                    route,
                    press_id,
                    code,
                    pressed,
                    repeat,
                    modifiers,
                });
            }
            return;
        }
        // macOS sends Ended/Cancelled after focus retirement has already cleared
        // scroll_fwd (observed with macOS 26.6.2). Consume the retired filter's
        // tail before the focus/scope and scroll-route gates discard it. It must
        // never inject or forward, but leaving it live blocks future contacts too.
        if let InputMsg::Scroll {
            source: SourceKind::Touchpad,
            phase,
            ..
        } = &msg
            && self.retired_scroll(origin, *phase)
        {
            self.filter_multifinger(origin, contacts::MultiEvent::Scroll(*phase));
            return;
        }
        if self.paused || self.epoch == 0 || !self.scope_allows(self.focus_scope.as_ref(), self.claim) {
            // 尚未接受移交、共享已暂停或旧实例焦点：远端的移动、按下、滚动不生效；抬起仍处理。
            let drop = match &msg {
                InputMsg::Motion { .. }
                | InputMsg::RelativeMotion { .. }
                | InputMsg::Scroll { .. }
                | InputMsg::KeyRepeat { .. } => true,
                // 手势的结束照常处理（Dock 不会停在半途）。
                InputMsg::Gesture { gesture, .. } => !gesture.ends(),
                InputMsg::TouchpadContacts(frame) => !frame.phase.ends(),
                InputMsg::Key { pressed, .. }
                | InputMsg::CapsKey { pressed, .. }
                | InputMsg::Button { pressed, .. } => *pressed,
                _ => false,
            };
            if drop {
                self.diagnostic_contact_gate(
                    origin,
                    &msg,
                    if self.paused {
                        5
                    } else if self.epoch == 0 {
                        6
                    } else {
                        7
                    },
                );
                return;
            }
        }
        // A keyboard-only source may take control without pointer motion.
        // Opening records, held-state sync and reflected releases do not start it.
        #[cfg(any(target_os = "macos", test))]
        if self.holder == me && origin != me && !self.paused && Self::starts_control(&msg) {
            self.control_peer = Some(origin);
        }
        match msg {
            InputMsg::VolumeKeyOrigin {
                action,
                origin: context,
            } => {
                if self.holder != me {
                    self.forward(origin, hops, msg);
                } else {
                    self.remote_volume_origins.insert(origin, (action, context));
                }
            }
            InputMsg::TouchpadContacts(frame) => self.receive_contacts(origin, frame),
            InputMsg::Forwarded { origin, hops, msg } => {
                if hops == 0
                    || hops > self.cfg.settings.max_forward_hops
                    || self.admitted_boots.get(&origin.device_id) != Some(&origin)
                    || matches!(*msg, InputMsg::Forwarded { .. })
                {
                    return;
                }
                self.on_input(from, origin.device_id, hops, *msg, now)
            }
            InputMsg::RelativeMotion {
                epoch,
                generation,
                seq,
                x,
                y,
            } => {
                self.receive_relative(origin, epoch, generation, seq, x, y);
            }
            InputMsg::Motion { seq, dx, dy } => {
                tracing::debug!(target: "oink_cursor_timing",
                    seq,
                    ?origin,
                    hops,
                    epoch = self.epoch,
                    dx,
                    dy,
                    "cursor latency: Motion received"
                );
                // These are our own deltas sent while a peer still held focus, reflected after
                // handoff. The local OS now owns our pointer. Replaying an absolute position
                // derived from them (possibly queued behind Dnd::Begin) rewinds newer local motion.
                if origin == me && self.holder == me {
                    tracing::debug!(
                        dx,
                        dy,
                        "discarding reflected motion after returning to its input source"
                    );
                    return;
                }
                if self.game_mode().active {
                    return;
                }
                if self.holder == me && self.claim != me {
                    // 岛：发来位移的源以为本机是焦点机，而本机只是在本机收回了焦点。不移动、不据此
                    // 移交——否则迟到的位移（链路停顿后一起到达）会让岛在同一个 epoch 上再移交一次，焦点分叉。
                    tracing::debug!(?origin, "island: ignoring remote motion");
                } else if self.holder == me {
                    self.remote_motion(origin, dx, dy, now);
                } else {
                    self.forward(origin, hops, msg);
                }
            }
            InputMsg::CapsKey { code, pressed } => {
                // The source already chose the key and target. Never transform or
                // forward it again when focus has moved since physical Caps DOWN.
                self.target_mapped_key(origin, KeyCode::CAPS_LOCK, code, pressed);
            }
            InputMsg::Key { code, pressed } => {
                self.remote_press(from, origin, hops, HeldItem::Key(code), pressed, msg);
            }
            InputMsg::Button { button, pressed } => {
                tracing::debug!(?origin, ?button, pressed, hops, holder = ?self.holder, "button trace: received network button");
                self.remote_press(from, origin, hops, HeldItem::Button(button), pressed, msg);
            }
            InputMsg::Scroll {
                source,
                dx,
                dy,
                unit,
                phase,
                wheel_steps,
                inverted,
            } => {
                // Retain a forwarding route only while its actual holder has
                // not changed. Focus changes clear it, so late finger/momentum
                // phases cannot be injected at the old holder or start at a new one.
                let target = match phase {
                    ScrollPhase::None => self.holder,
                    ScrollPhase::Began => {
                        self.scroll_fwd
                            .entry(origin)
                            .or_insert_with(|| ScrollRoute::new(self.holder));
                        self.holder
                    }
                    _ => match self.scroll_fwd.get(&origin).copied() {
                        Some(route) if route.target == self.holder => route.target,
                        _ => return,
                    },
                };
                let direction = if target == me
                    && self.cfg.os == Os::MacOS
                    && source == SourceKind::Touchpad
                    && phase != ScrollPhase::None
                    && matches!(unit, ScrollAmount::Pixels | ScrollAmount::Reference)
                    && let Some(peer) = self.peers.get(&origin).filter(|peer| peer.os == Os::MacOS)
                    && let Some(route) = self.scroll_fwd.get_mut(&origin)
                {
                    route.mac_direction.direction(phase, || MacScrollDirection {
                        // 0.3.7 has a session profile but no per-event inversion bit.
                        source: inverted.unwrap_or(peer.feel.natural_scroll_touchpad),
                        target: self
                            .mac_scroll_probe
                            .map_or(self.feel.natural_scroll_touchpad, |probe| probe()),
                    })
                } else {
                    None
                };
                if self.scroll_fwd.get_mut(&origin).is_some_and(|r| r.phase(phase)) {
                    self.scroll_fwd.remove(&origin);
                }
                if target != me {
                    self.forward(origin, hops, msg);
                    return;
                }
                if source == SourceKind::Touchpad
                    && !self.filter_multifinger(origin, contacts::MultiEvent::Scroll(phase))
                {
                    return;
                }
                self.inject_scroll(origin, source, dx, dy, unit, phase, wheel_steps, direction);
            }
            InputMsg::HeldSync { keys, buttons } => self.held_sync(from, origin, &keys, &buttons),
            InputMsg::KeyRepeat { code, n } => self.remote_repeat(origin, hops, code, n, msg),
            InputMsg::Gesture { gesture, .. } => self.remote_gesture(origin, hops, gesture, msg),
            InputMsg::Volume { .. } => {}
        }
    }

    fn is_held(&self, origin: DeviceId, item: HeldItem) -> bool {
        self.held.get(&origin).is_some_and(|h| match item {
            HeldItem::Key(k) => h.keys.contains_key(&k),
            HeldItem::Button(b) => h.buttons.contains(&b),
        })
    }

    /// Remove one path's claim; another path (e.g. a modifier snapshot) can still hold it.
    fn forget_press_route(&mut self, from: DeviceId, origin: DeviceId, item: HeldItem) -> bool {
        let Some(routes) = self.press_routes.get_mut(&(origin, item)) else {
            return from == origin; // Locally established state, e.g. drag handoff.
        };
        routes.remove(&from) && routes.is_empty()
    }

    fn release_press(&mut self, origin: DeviceId, item: HeldItem) {
        self.press_routes.remove(&(origin, item));
        if let Some(dst) = self.forwarded.remove(&(origin, item)) {
            self.send(dst, forwarded_release(self.admitted_boots[&origin], item));
        } else {
            match item {
                HeldItem::Key(code) => self.target_key(origin, code, false),
                HeldItem::Button(button) => self.target_button(origin, button, false),
            }
        }
    }

    /// 键或按钮的按下/抬起到达目标端。本机已不是焦点机时，按下转发给焦点机，抬起走同一路径。
    fn remote_press(
        &mut self,
        from: DeviceId,
        origin: DeviceId,
        hops: u8,
        item: HeldItem,
        pressed: bool,
        msg: InputMsg,
    ) {
        // A relay may synthesize this release after losing its upstream. It only
        // relinquishes that path, just as an empty HeldSync does; a direct modifier
        // snapshot can still hold the same key through a healthy source connection.
        if !pressed && self.press_routes.contains_key(&(origin, item)) && !self.forget_press_route(from, origin, item) {
            return;
        }
        // Preserve native drag ownership while applying source button transitions.
        match (item, pressed) {
            (HeldItem::Button(MouseButton::Left), false) => {
                if self.dnd_original_up(origin) {
                    return;
                }
                self.dnd_left_released(origin);
            }
            (HeldItem::Key(KeyCode::ESCAPE), true)
                if (self.holder == self.me() || self.dnd_drop_released()) && self.dnd_escape(origin) =>
            {
                return;
            }
            _ => {}
        }
        if let Some(&dst) = self.forwarded.get(&(origin, item)) {
            if !pressed {
                self.forwarded.remove(&(origin, item));
                self.press_routes.remove(&(origin, item));
            } else {
                self.press_routes.entry((origin, item)).or_default().insert(from);
            }
            self.send(
                dst,
                Message::Input(InputMsg::Forwarded {
                    origin: self.admitted_boots[&origin],
                    hops: hops.saturating_add(1),
                    msg: Box::new(msg),
                }),
            );
            return;
        }
        let already = self.is_held(origin, item);
        if pressed && !already && self.holder != self.me() {
            let dst = self.holder;
            if self.forward(origin, hops, msg) {
                self.forwarded.insert((origin, item), dst);
                self.forwarded_sync.insert((origin, dst));
                self.press_routes.entry((origin, item)).or_default().insert(from);
                return;
            }
        }
        match item {
            HeldItem::Key(code) => {
                self.target_key(origin, code, pressed);
            }
            HeldItem::Button(b) => self.target_button(origin, b, pressed),
        }
        if pressed && self.is_held(origin, item) {
            // A stale-view press A -> B -> C belongs to B's ordered stream at C.
            // A's direct HeldSync describes only A -> C and may legitimately omit it.
            // Modifiers can also arrive directly after FocusState, so retain both paths.
            self.press_routes.entry((origin, item)).or_default().insert(from);
        }
    }

    /// 源机的按键重复到达目标端：按下时转发出去的键跟着转发；本机为该源按着这个键时注入一次重复。
    /// 从不据此按下（键已被释放，例如心跳超时之后），序号不比已注入的大时忽略（重复投递）。
    fn remote_repeat(&mut self, origin: DeviceId, hops: u8, code: KeyCode, n: u32, msg: InputMsg) {
        if let Some(&dst) = self.forwarded.get(&(origin, HeldItem::Key(code))) {
            self.send(
                dst,
                Message::Input(InputMsg::Forwarded {
                    origin: self.admitted_boots[&origin],
                    hops: hops.saturating_add(1),
                    msg: Box::new(msg),
                }),
            );
            return;
        }
        if origin == self.me() || !repeatable(code) {
            return;
        }
        let Some(h) = self.held.get_mut(&origin) else {
            return;
        };
        let Some(&mapped) = h.keys.get(&code) else {
            tracing::debug!(?origin, "KeyRepeat for a key that is not held: ignored");
            return;
        };
        let last = h.repeats.entry(code).or_insert(0);
        if n <= *last {
            tracing::debug!(?origin, n, last = *last, "duplicate KeyRepeat: ignored");
            return;
        }
        *last = n;
        if !repeatable(mapped) {
            return;
        }
        if self.send_volume(origin, code, true, true) {
            return;
        }
        self.out
            .push(Output::Inject(self.native_key_event(origin, mapped, true)));
    }

    /// 源机的触摸板 Gesture 到达目标端：开始时转发出去的，后续阶段仍跟着转发；
    /// 源机锁定目标后发来的后续阶段，即使本机已不是焦点机也在本机注入。
    fn remote_gesture(&mut self, origin: DeviceId, hops: u8, gesture: Gesture, msg: InputMsg) {
        let continuing = !gesture.starts();
        if continuing && let Some(&dst) = self.gesture_fwd.get(&origin) {
            if gesture.ends() {
                self.gesture_fwd.remove(&origin);
            }
            self.send(
                dst,
                Message::Input(InputMsg::Forwarded {
                    origin: self.admitted_boots[&origin],
                    hops: hops.saturating_add(1),
                    msg: Box::new(msg),
                }),
            );
            return;
        }
        if !continuing {
            self.gesture_fwd.remove(&origin);
            let dst = self.holder;
            if dst != self.me() && self.forward(origin, hops, msg) {
                if !gesture.ends() {
                    self.gesture_fwd.insert(origin, dst);
                }
                return;
            }
        }
        if !self.filter_multifinger(origin, contacts::MultiEvent::Gesture(gesture)) {
            return;
        }
        // Only the final Mac receiver interprets Mac capture metadata. Keep
        // old sources' profile approximation stable until this swipe ends.
        let mut gesture = gesture;
        if self.cfg.os == Os::MacOS
            && let Gesture::DockSwipe { axis, inverted, .. } = &mut gesture
            && *axis != oink_foundation::input::SwipeAxis::Pinch
        {
            if let Some(peer) = self.peers.get(&origin).filter(|p| p.os == Os::MacOS) {
                if inverted.is_none() {
                    let previous = match self.gesture_active.get(&origin) {
                        Some(Gesture::DockSwipe { inverted, .. }) if continuing => *inverted,
                        _ => None,
                    };
                    *inverted = previous.or(Some(peer.feel.natural_scroll_touchpad));
                }
            } else {
                *inverted = None;
            }
        }
        if gesture.ends() {
            self.gesture_active.remove(&origin);
        } else {
            self.gesture_active.insert(origin, gesture);
        }
        self.out.push(Output::Inject(InjectEvent::Gesture(gesture)));
    }

    /// 转发给本机所知的焦点机；返回是否已转发。
    fn forward(&mut self, origin: DeviceId, hops: u8, msg: InputMsg) -> bool {
        let dst = self.holder;
        if dst == self.me() || dst == origin && hops > 0 || hops >= self.cfg.settings.max_forward_hops {
            return false;
        }
        if !self.reachable(dst) {
            return false;
        }
        self.send(
            dst,
            Message::Input(InputMsg::Forwarded {
                origin: self.admitted_boots[&origin],
                hops: hops + 1,
                msg: Box::new(msg),
            }),
        );
        true
    }

    fn remote_motion(&mut self, origin: DeviceId, dx: f64, dy: f64, now: Micros) {
        if dx != 0. || dy != 0. {
            self.last_pointer_source = Some(origin);
            if self.cfg.os == Os::MacOS && self.game.mode == GameMode::Auto && dx.is_finite() && dy.is_finite() {
                self.game.owner.remote_capture.motion(now);
            }
        }
        let me = self.me();
        let from = match self.pointer.clone() {
            Some(p) => p,
            None => match self.displays.first() {
                Some(d) => ScreenPos::new(ScreenId::new(me, d.key.clone()), d.bounds.center()),
                None => return,
            },
        };
        let scale = self
            .layout
            .reference_per_native_unit(&from.screen)
            .unwrap_or_else(|| self.reference_per_native_unit());
        let gain = self.layout.remote_pointer_gain(&from.screen, origin);
        let delta = (dx * gain / scale, dy * gain / scale);
        if self.system_clip_remote_motion(&from, origin, dx, dy, delta, now) {
            return;
        }
        if let Some(disposition) = self.gap_motion(&from, (dx, dy), origin, now) {
            if disposition == Disposition::Pass {
                let at = self.pointer.as_ref().unwrap();
                self.out.push(Output::Inject(self.pushed_move(at, dx, dy, origin)));
            }
            return;
        }
        let r = self.layout.step_from_source(&from, (dx, dy), origin);
        if r.to.screen.device == me {
            self.button_diagnostics.end_episode();
            self.retain_resistance(&r.to, origin, delta);
            self.pointer = Some(r.to.clone());
            let ev = if r.blocked_x || r.blocked_y || self.cfg.os == Os::Windows {
                // Walls need the original delta (bug 8); Windows also uses it as
                // capture motion evidence, even when an application clips the cursor.
                self.pushed_move(&r.to, dx, dy, origin)
            } else {
                InjectEvent::MoveTo { pos: r.to.local }
            };
            self.out.push(Output::Inject(ev));
            if !self.dnd_follow_edge(origin, &r.to, delta) {
                self.dnd_off_edge();
            }
            return;
        }
        if self.leave_blocked() || !self.input_ready(r.to.screen.device) {
            self.diagnostic(DecisionKind::Refused, self.refusal_reason(), Some(&r.to));
            self.resistance = None;
            // 当作墙：留在当前屏幕内。
            if let Some(p) = self.clamp_move(&from, dx, dy, origin) {
                self.out.push(Output::Inject(self.pushed_move(&p, dx, dy, origin)));
                self.pointer = Some(p.clone());
                if self.handoff_blocked() {
                    // 拖动中推边。
                    if let Some(scale) = self.layout.reference_per_native_unit(&from.screen) {
                        self.dnd_push(origin, &from, r.to, (dx * gain / scale, dy * gain / scale), p.local);
                    }
                } else {
                    self.dnd_off_edge();
                }
            }
            return;
        }
        if let Some(p) = self.clamp_move(&from, dx, dy, origin) {
            self.retain_resistance(&p, origin, delta);
            if !self.push_resistance(origin, &p, Some(&from), &r.to, delta, now) {
                self.diagnostic(DecisionKind::Refused, DecisionReason::Resistance, Some(&r.to));
                self.out.push(Output::Inject(self.pushed_move(&p, dx, dy, origin)));
                self.pointer = Some(p);
                return;
            }
            self.pointer = Some(p);
        }
        self.diagnostic_log(line!(), "remote edge crossing: requesting handoff", self.epoch + 1);
        tracing::info!(?origin, to = ?r.to.screen.device, epoch = self.epoch + 1,
            reason = "pointer crossed edge", "focus handoff requested");
        if let Some(d) = self.diagnostics.as_ref().filter(|d| d.enabled()) {
            d.crossing_with_zone(
                self.layout.clone(),
                self.epoch + 1,
                &from,
                Point::new(dx, dy),
                false,
                false,
                self.crossing_uses_zone(&from, (dx, dy), false),
                &r.to,
                self.departure_evidence(&from),
            );
        }
        // The native departure position is clamped for freezing. The trail
        // must retain the full crossing step, including its off-screen part;
        // clipping only x/y here would turn a shallow diagonal into a kink.
        let trail_head = Point::new(from.local.x + delta.0, from.local.y + delta.1);
        self.hand_off(r.to, Some(trail_head));
    }

    #[allow(clippy::too_many_arguments)] // Scroll fields plus the original source identity.
    fn inject_scroll(
        &mut self,
        origin: DeviceId,
        source: SourceKind,
        dx: f64,
        dy: f64,
        unit: ScrollAmount,
        phase: ScrollPhase,
        wheel_steps: Option<Point>,
        direction: Option<MacScrollDirection>,
    ) {
        let s = &self.cfg.settings;
        let invert =
            source == SourceKind::Mouse && phase == ScrollPhase::None && self.resolved_transform(origin).reverse_wheel;
        let sign = if invert || direction.is_some_and(|d| d.source != d.target) {
            -1.0
        } else {
            1.0
        };
        let out_unit = s.scroll_output.unwrap_or(match self.cfg.os {
            Os::Windows => ScrollUnit::Line,
            _ => ScrollUnit::Pixel,
        });
        let mpu = LEGACY_SCROLL_REFERENCE_PER_PIXEL;
        let lpn = self.feel.wheel_lines_per_notch.filter(|v| *v > 0.0).unwrap_or(1.0);
        // OFF events carry their own native steps. The base Lines remain intact
        // for old receivers; absence deliberately keeps the original target-line
        // mapping. Never reconstruct the mode or steps from mutable peer state.
        if let Some(steps) = wheel_steps
            .filter(|_| source == SourceKind::Mouse && phase == ScrollPhase::None && unit == ScrollAmount::Lines)
        {
            self.out.push(Output::Inject(InjectEvent::Scroll {
                dx: steps.x * sign * s.remote_scroll_speed,
                dy: steps.y * sign * s.remote_scroll_speed,
                unit: ScrollUnit::Line,
                phase,
                inverted: None,
            }));
            return;
        }
        // A fixed 32 source pixels per line retains the default wheel fallback
        // without feeding layout screen size back into pixel scrolling.
        let k = match (unit, out_unit) {
            (ScrollAmount::Pixels, ScrollUnit::Pixel) => 1.0,
            (ScrollAmount::Pixels, ScrollUnit::Line) => 1.0 / SCROLL_PIXELS_PER_LINE / lpn,
            (ScrollAmount::Reference, ScrollUnit::Pixel) => 1.0 / mpu,
            (ScrollAmount::Lines, ScrollUnit::Pixel) => SCROLL_PIXELS_PER_LINE,
            (ScrollAmount::Reference, ScrollUnit::Line) => 1.0 / mpu / SCROLL_PIXELS_PER_LINE / lpn,
            (ScrollAmount::Lines, ScrollUnit::Line) => 1.0 / lpn,
        };
        let wheel = oink_foundation::input::ScrollInjection {
            dx: dx * k * sign * s.remote_scroll_speed,
            dy: dy * k * sign * s.remote_scroll_speed,
            unit: out_unit,
            phase,
        };
        let event = if self.cfg.os == Os::Windows
            && source == SourceKind::Touchpad
            && matches!(unit, ScrollAmount::Reference | ScrollAmount::Pixels)
            && phase != ScrollPhase::None
            && (!self.touchpad_options_enabled(origin)
                || self.cfg.settings.touchpad_injection && self.cfg.settings.mac_scroll_feel)
        {
            InjectEvent::TouchpadScroll {
                dx: dx * sign * s.remote_scroll_speed,
                dy: dy * sign * s.remote_scroll_speed,
                pixels_per_reference: if unit == ScrollAmount::Pixels { 1.0 } else { 1.0 / mpu },
                wheel,
            }
        } else {
            InjectEvent::Scroll {
                dx: wheel.dx,
                dy: wheel.dy,
                unit: wheel.unit,
                phase,
                inverted: direction.map(|d| d.target),
            }
        };
        self.out.push(Output::Inject(event));
    }

    fn held_sync(&mut self, from: DeviceId, origin: DeviceId, keys: &[KeyCode], buttons: &[MouseButton]) {
        if let Some(h) = self.held.get(&origin) {
            let stale_keys: Vec<KeyCode> = h.keys.keys().filter(|k| !keys.contains(k)).copied().collect();
            let mut stale_buttons: Vec<MouseButton> =
                h.buttons.iter().filter(|b| !buttons.contains(b)).copied().collect();
            if self.dnd_keep_left(origin, buttons) {
                // 拖拽刚交到本机，输入源还没改目标。
                stale_buttons.retain(|b| *b != MouseButton::Left);
            }
            for k in stale_keys {
                if self.forget_press_route(from, origin, HeldItem::Key(k)) {
                    tracing::warn!(?origin, "HeldSync: releasing key the source no longer holds");
                    self.target_key(origin, k, false);
                }
            }
            for b in stale_buttons {
                if self.forget_press_route(from, origin, HeldItem::Button(b)) {
                    tracing::warn!(?origin, ?b, "HeldSync: releasing button the source no longer holds");
                    self.target_button(origin, b, false);
                }
            }
        }
        let stale_fwd: Vec<HeldItem> = self
            .forwarded
            .keys()
            .filter(|(o, item)| {
                *o == origin
                    && match item {
                        HeldItem::Key(k) => !keys.contains(k),
                        HeldItem::Button(b) => !buttons.contains(b),
                    }
            })
            .map(|(_, item)| *item)
            .collect();
        for item in stale_fwd {
            if self.forget_press_route(from, origin, item) {
                self.release_press(origin, item);
            }
        }
    }

    // ================= 目标端注入 =================

    fn active_volume_exit(&self) -> Option<crate::input::VolumeRoute> {
        self.volume_exit.as_ref().and_then(|probe| probe()).filter(|route| {
            route.source == self.cfg.boot
                && route.target.device_id != self.me()
                && self.admitted_boots.get(&route.target.device_id) == Some(&route.target)
                && self.reachable(route.target.device_id)
        })
    }

    fn begin_volume(&mut self, origin: DeviceId, code: KeyCode, route: crate::input::VolumeRoute) {
        let exit = route.target.device_id;
        // Use source HID modifiers before the destination's Cmd/Ctrl remapping.
        let meta = self.volume_modifiers(origin) & 0x88 != 0;
        let target = if meta {
            VolumeTarget::Forwarding
        } else {
            self.volume_press_id = self
                .volume_press_id
                .checked_add(1)
                .expect("volume press sequence exhausted");
            VolumeTarget::Exit {
                route,
                press_id: self.volume_press_id,
            }
        };
        self.volume_decision(origin, code, Some(exit), meta);
        self.volume_targets.insert((origin, code), target);
        self.held.entry(origin).or_default().keys.insert(code, code);
        if meta {
            if origin == self.me() {
                self.mask_menu_keys();
            } else {
                self.inject_menu_mask();
            }
        }
        self.send_volume(origin, code, true, false);
    }
    fn volume_modifiers(&self, origin: DeviceId) -> u8 {
        let mut modifiers = 0u8;
        if origin == self.me() {
            for key in self.keys.keys().filter(|k| k.is_modifier()) {
                modifiers |= 1 << (key.usage() - 0xe0);
            }
        } else if let Some(held) = self.held.get(&origin) {
            for key in held.keys.keys().filter(|k| k.is_modifier()) {
                modifiers |= 1 << (key.usage() - 0xe0);
            }
        }
        modifiers
    }
    fn send_volume(&mut self, origin: DeviceId, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        let Some(target) = self.volume_targets.get(&(origin, code)).cloned() else {
            return false;
        };
        match target {
            VolumeTarget::Forwarding => {
                // Mute is a toggle: auto-repeat must never toggle it again.
                let mute = code == KeyCode::new(12, 0xe2) || code == KeyCode::keyboard(0x7f);
                if pressed && !(mute && repeat) {
                    self.out.push(Output::Status(StatusEvent::AudioVolumeKey { code }));
                }
            }
            VolumeTarget::Exit { route, press_id } => self.send(
                route.target.device_id,
                Message::Input(InputMsg::Volume {
                    route,
                    press_id,
                    code,
                    pressed,
                    repeat,
                    modifiers: self.volume_modifiers(origin),
                }),
            ),
        }
        if !pressed {
            self.volume_targets.remove(&(origin, code));
        }
        true
    }

    fn target_key(&mut self, origin: DeviceId, code: KeyCode, pressed: bool) {
        // Source-device brightness gestures are meaningful only to a Mac target.
        // Ignore them before transforms/held state, so Windows never injects an
        // unsupported key or reports a platform mapping error.
        if self.cfg.os == Os::Windows && code.is_brightness() {
            return;
        }
        if !pressed {
            self.press_routes.remove(&(origin, HeldItem::Key(code)));
        }
        let mapped = self.map_key(origin, code);
        if (pressed && mapped == KeyCode::NONE)
            || (!pressed
                && self
                    .held
                    .get(&origin)
                    .is_some_and(|h| h.keys.get(&code) == Some(&KeyCode::NONE)))
        {
            self.target_mapped_key(origin, code, KeyCode::NONE, pressed);
            return;
        }
        if code.is_volume() && !(origin == self.me() && self.keyboard_local()) {
            if pressed
                && !self.held.get(&origin).is_some_and(|h| h.keys.contains_key(&code))
                && self.active_volume_exit().is_none()
            {
                self.volume_decision(origin, code, None, false);
            }
            if pressed
                && !self.held.get(&origin).is_some_and(|h| h.keys.contains_key(&code))
                && let Some(exit) = self.active_volume_exit()
            {
                self.begin_volume(origin, code, exit);
                return;
            }
            if !pressed && self.send_volume(origin, code, false, false) {
                if let Some(h) = self.held.get_mut(&origin) {
                    h.keys.remove(&code);
                    h.repeats.remove(&code);
                }
                return;
            }
        }
        if code == KeyCode::MENU_MASK && self.cfg.os != Os::Windows {
            // 菜单遮罩键只对 Windows 有意义，其他系统忽略。
            return;
        }
        self.target_mapped_key(origin, code, mapped, pressed);
    }

    fn target_mapped_key(&mut self, origin: DeviceId, code: KeyCode, mapped: KeyCode, pressed: bool) {
        let h = self.held.entry(origin).or_default();
        if pressed {
            if h.keys.contains_key(&code) {
                return;
            }
            h.keys.insert(code, mapped);
            if mapped == KeyCode::NONE {
                return;
            }
            let rc = self.key_refs.entry(mapped).or_insert(0);
            *rc += 1;
            if *rc == 1 {
                if let Some(observe) = self.injected_key_observer {
                    observe(mapped, true);
                }
                self.out
                    .push(Output::Inject(self.native_key_event(origin, mapped, true)));
            }
            // Reverse arrival order: B passed its modifier to Windows before
            // A's mapped DOWN arrived. Keep B's original identity and other
            // destinations. From now on, the last contributor owns one
            // injected UP. No additional DOWN is needed for B.
            let me = self.me();
            if self.cfg.os == Os::Windows
                && origin != me
                && mapped.is_modifier()
                && let Some(local) = self
                    .keys
                    .get_mut(&mapped)
                    .and_then(|targets| targets.iter_mut().find(|target| **target == Target::Local))
                && let std::collections::hash_map::Entry::Vacant(entry) =
                    self.held.entry(me).or_default().keys.entry(mapped)
            {
                *local = Target::LocalInjected;
                entry.insert(mapped);
                *self.key_refs.get_mut(&mapped).expect("injected key has a reference") += 1;
                self.keyboard.adopt_injected(mapped);
            }
        } else {
            let Some(mapped) = h.keys.remove(&code) else {
                return;
            };
            h.repeats.remove(&code);
            self.release_key_ref(mapped);
        }
    }

    fn target_button(&mut self, origin: DeviceId, button: MouseButton, pressed: bool) {
        if !pressed {
            self.press_routes.remove(&(origin, HeldItem::Button(button)));
        }
        tracing::debug!(
            ?origin,
            ?button,
            pressed,
            held = self.held.get(&origin).is_some_and(|h| h.buttons.contains(&button)),
            "button trace: received at target"
        );
        let h = self.held.entry(origin).or_default();
        if pressed {
            if !h.buttons.insert(button) {
                return;
            }
            self.button_diagnostics.press(origin, button, self.dnd.now, None);
            let rc = self.button_refs.entry(button).or_insert(0);
            *rc += 1;
            if *rc == 1 {
                if button == MouseButton::Left {
                    self.dnd.press_origin = self.pointer.clone();
                }
                self.out
                    .push(Output::Inject(InjectEvent::Button { button, pressed: true }));
            }
        } else {
            if !h.buttons.remove(&button) {
                return;
            }
            self.button_diagnostics.release(origin, button);
            self.release_button_ref(button);
        }
    }

    fn release_key_ref(&mut self, code: KeyCode) {
        if let Some(rc) = self.key_refs.get_mut(&code) {
            *rc -= 1;
            if *rc == 0 {
                self.key_refs.remove(&code);
                if let Some(observe) = self.injected_key_observer {
                    observe(code, false);
                }
                self.out.push(Output::Inject(InjectEvent::Key { code, pressed: false }));
            }
        }
    }

    fn release_button_ref(&mut self, button: MouseButton) {
        if let Some(rc) = self.button_refs.get_mut(&button) {
            *rc -= 1;
            if *rc == 0 {
                self.button_refs.remove(&button);
                self.out
                    .push(Output::Inject(InjectEvent::Button { button, pressed: false }));
            }
        }
    }

    /// 释放为某个源按下的所有键和按钮（断线、心跳超时）。
    fn release_origin(&mut self, origin: DeviceId) {
        self.button_diagnostics.release_origin(origin);
        self.multifinger.remove(&origin);
        if self.pending_contacts.origin == Some(origin) {
            self.pending_contacts.clear();
        }
        if self.contacts_received.is_some_and(|(peer, _)| peer == origin) {
            self.cancel_received_contacts();
        }
        let volume: Vec<_> = self
            .volume_targets
            .keys()
            .filter(|(o, _)| *o == origin)
            .map(|(_, k)| *k)
            .collect();
        for code in volume {
            self.target_key(origin, code, false);
        }
        if let Some(g) = self.gesture_active.remove(&origin) {
            // 源断线时手势停在半途（Dock 轻扫停在中间）：补一个取消。
            let cancel = match g {
                Gesture::DockSwipe {
                    axis,
                    progress,
                    inverted,
                    ..
                } => Gesture::DockSwipe {
                    axis,
                    phase: GesturePhase::Cancelled,
                    progress,
                    velocity: 0.0,
                    inverted,
                },
                Gesture::Magnify { .. } => Gesture::Magnify {
                    phase: GesturePhase::Cancelled,
                    amount: 0.0,
                },
                Gesture::Rotate { .. } => Gesture::Rotate {
                    phase: GesturePhase::Cancelled,
                    degrees: 0.0,
                },
                Gesture::SmartMagnify => Gesture::SmartMagnify,
            };
            if cancel != Gesture::SmartMagnify {
                self.out.push(Output::Inject(InjectEvent::Gesture(cancel)));
            }
        }
        if let Some(h) = self.held.remove(&origin) {
            for (code, mapped) in h.keys {
                self.press_routes.remove(&(origin, HeldItem::Key(code)));
                self.release_key_ref(mapped);
            }
            for b in h.buttons {
                self.press_routes.remove(&(origin, HeldItem::Button(b)));
                self.release_button_ref(b);
            }
        }
    }

    pub(super) fn release_local_transformed(&mut self) {
        for (physical, mapped) in std::mem::take(&mut self.local_mapped) {
            if physical != mapped && mapped != KeyCode::NONE {
                self.out.push(Output::Inject(InjectEvent::Key {
                    code: mapped,
                    pressed: false,
                }));
            }
        }
        self.local_rewrite = None;
    }
    pub fn local_rewrite(&self) -> Option<oink_foundation::input::LocalRewrite> {
        self.local_rewrite
    }
    pub fn local_modifier_mapping(&self) -> (Vec<(KeyCode, KeyCode)>, Vec<KeyCode>) {
        (
            self.local_mapped
                .iter()
                .chain(self.held.get(&self.me()).into_iter().flat_map(|h| h.keys.iter()))
                .map(|(&from, &to)| (from, to))
                .collect(),
            self.key_refs.keys().filter(|k| k.is_modifier()).copied().collect(),
        )
    }
    pub fn set_local_input_transform(&mut self, settings: oink_foundation::input_transform::InputTransform) {
        self.input_transforms.insert(self.me(), settings);
    }

    pub fn set_peer_input_transform(
        &mut self,
        boot: oink_foundation::session::Boot,
        transform: Option<oink_foundation::input_transform::InputTransform>,
    ) {
        if boot.device_id == self.me() || self.admitted_boots.get(&boot.device_id) != Some(&boot) {
            return;
        }
        if let Some(transform) = transform {
            self.input_transforms.insert(boot.device_id, transform);
        } else {
            self.input_transforms.remove(&boot.device_id);
        }
    }
    pub fn set_input_transforms(
        &mut self,
        settings: HashMap<DeviceId, oink_foundation::input_transform::InputTransform>,
    ) {
        self.input_transforms = settings;
    }
    fn resolved_transform(&self, origin: DeviceId) -> oink_foundation::input_transform::TargetTransform {
        let source_os = if origin == self.me() {
            self.cfg.os
        } else {
            self.peers.get(&origin).map_or(Os::Other, |p| p.os)
        };
        self.input_transforms.get(&origin).map_or_else(
            || {
                oink_foundation::input_transform::InputTransform::initial(source_os.as_str())
                    .resolve(self.me(), self.cfg.os.as_str())
            },
            |s| s.resolve(self.me(), self.cfg.os.as_str()),
        )
    }
    fn map_key(&self, origin: DeviceId, code: KeyCode) -> KeyCode {
        let keyboard = self.resolved_transform(origin).keyboard;
        if origin == self.me()
            && self.cfg.os == Os::MacOS
            && keyboard
                .table
                .iter()
                .find(|m| m.from == code)
                .is_some_and(|m| oink_foundation::input_transform::mac_local_mapping_hint(*m).is_some())
        {
            // Caps Lock owns HID/TSM lock state, NX media keys own system events,
            // and Fn owns its separate modifier state. A session keycode rewrite
            // cannot transform those paths correctly; skip this entry locally.
            return code;
        }
        let mapped = keyboard.map(code);
        // Older Windows sources forwarded Num Lock. Never toggle a Windows
        // receiver (including via Mac Clear) or clear a Mac app on their
        // behalf. Keep Mac-to-Mac Clear and explicit remaps in both directions.
        // NONE uses the usual held-key path, including UP after a map edit.
        if origin != self.me()
            && code == NUM_LOCK
            && mapped == code
            && (self.cfg.os == Os::Windows || self.peers.get(&origin).is_some_and(|p| p.os == Os::Windows))
        {
            return KeyCode::NONE;
        }
        mapped
    }

    // ================= 焦点 =================

    /// 本机是焦点机，把焦点交给 `dst` 所在的设备，并立即冻结源光标。
    fn hand_off(&mut self, dst: ScreenPos, trail_head: Option<Point>) {
        self.hand_off_with_entry(dst, trail_head, false);
    }

    /// `pointer_shortcut` sends the explicit hidden-screen entry (0x1301).
    pub(super) fn hand_off_with_entry(&mut self, dst: ScreenPos, trail_head: Option<Point>, pointer_shortcut: bool) {
        self.suspend_focus_lock();
        self.diagnostic_state("departing");
        self.diagnostic(DecisionKind::Handoff, DecisionReason::EdgeCrossed, Some(&dst));
        let epoch = self.epoch + 1;
        oink_foundation::handoff_timing::emit(oink_foundation::handoff_timing::Event::new(
            oink_foundation::handoff_timing::Stage::RoutingDecision,
            oink_foundation::handoff_timing::Token { epoch, sequence: 0 },
        ));
        self.focus_scope = Some(self.new_focus_scope());
        self.focus_joined = true;
        if self.fresh_join {
            self.local_click_cancel_own();
            self.last_pointer_source = Some(self.me());
        }
        let to = dst.screen.device;
        self.diagnostic_log(line!(), "focus handoff", epoch);
        tracing::info!(epoch, ?to, display = %dst.screen.display, "focus handoff");
        if let Some(m) = self.take_dnd_enter(to, epoch) {
            self.send(to, m);
        }
        self.trail_handoff(&dst, epoch, trail_head);
        let enter = if pointer_shortcut {
            ControlMsg::MovePointerEnter {
                epoch,
                display: dst.screen.display.clone(),
                pos: dst.local,
                scope: self.focus_scope.clone(),
                pointer_source: self.last_pointer_source,
            }
        } else {
            ControlMsg::FocusEnter {
                epoch,
                display: dst.screen.display.clone(),
                pos: dst.local,
                scope: self.focus_scope.clone(),
                pointer_source: self.last_pointer_source,
            }
        };
        self.pending_focus_entry = Some((to, enter.clone()));
        self.send(to, Message::Control(enter));
        let others: Vec<DeviceId> = self
            .peers
            .iter()
            .filter(|(d, p)| **d != to && p.connected)
            .map(|(d, _)| *d)
            .collect();
        for d in others {
            self.send(
                d,
                Message::Control(ControlMsg::FocusState {
                    lock_state: self.focus_lock.clone(),
                    epoch,
                    holder: to,
                    scope: self.focus_scope.clone(),
                    session: Some(self.session),
                }),
            );
        }
        self.claim = to;
        self.become_source(epoch, to);
        #[cfg(any(target_os = "macos", test))]
        if self.last_pointer_source == Some(self.me()) {
            self.control_peer = Some(to);
        }
    }

    pub(super) fn cancel_source_scroll(&mut self) {
        let Some(route) = self.scroll_target else { return };
        // macOS can deliver finger and momentum phases independently, including
        // an Ended with no momentum. Before discarding physical tails at a focus
        // or capture boundary, close both live parts at the ORIGINAL target.
        // Otherwise that target's shared multifinger filter waits for an end the
        // source has swallowed, and rejects later native contacts as well.
        for phase in [
            Some(ScrollPhase::Cancelled),
            route.momentum.then_some(ScrollPhase::MomentumEnded),
        ]
        .into_iter()
        .flatten()
        {
            match route.target {
                Target::Remote(to) => self.send(
                    to,
                    Message::Input(InputMsg::Scroll {
                        source: SourceKind::Touchpad,
                        dx: 0.,
                        dy: 0.,
                        unit: ScrollAmount::Reference,
                        phase,
                        wheel_steps: None,
                        inverted: None,
                    }),
                ),
                Target::Local => self.out.push(Output::Inject(InjectEvent::Scroll {
                    dx: 0.,
                    dy: 0.,
                    unit: ScrollUnit::Pixel,
                    phase,
                    inverted: None,
                })),
                _ => {}
            }
        }
        self.scroll_target = Some(ScrollRoute {
            target: Target::Dropped,
            ..route
        });
    }

    fn drop_scroll_remainder(&mut self) {
        if !self.mouse_local() {
            self.cancel_source_contacts();
            self.cancel_local_gesture();
        }
        self.retire_received_multifinger();
        if !self.mouse_local() {
            self.cancel_source_scroll();
        }
        self.scroll_fwd.clear();
    }

    fn become_source(&mut self, epoch: u64, holder: DeviceId) {
        let was_gap = self.gap.take().is_some();
        self.gap_input.modifiers.clear();
        let me = self.me();
        // The keyboard may already target the destination while our pointer
        // is still visible. A real departure must park it exactly once.
        let was_holder = self.holder == me || self.fresh_join;
        self.fresh_join = false;
        let same_holder = self.holder == holder;
        #[cfg(any(target_os = "macos", test))]
        if !same_holder {
            self.control_peer = None;
        }
        if !same_holder && !self.keyboard_local() {
            self.cancel_caps();
        }
        if was_holder {
            self.dnd_focus_left();
        }
        if !same_holder || was_holder {
            self.drop_scroll_remainder();
        }
        self.epoch = epoch;
        self.holder = holder;
        self.publish_lock_escape();
        if same_holder && !was_holder && self.locked_device() == Some(holder) {
            self.keep_game_focus_epoch();
        }
        self.forget_edge_pressure();
        self.unconfirmed_since = None;
        self.rejoin = false;
        self.enter_due = None;
        if was_holder {
            if !was_gap {
                self.local_cursor = self.pointer.clone();
            }
            self.exit_point = self.pointer.clone();
            self.ref_display = self.pointer.as_ref().map(|p| p.screen.display.clone());
            // Leaving a shared destination hides its cursor regardless of its
            // physical source mode. An independent cursor revealed during gap
            // travel already belongs to the local mouse and stays usable.
            if !self.mouse_local() || !was_gap || self.local_mouse_hidden {
                self.local_mouse_hidden = self.mouse_local();
                let park = self.park_point();
                self.out.push(Output::SetMode(CaptureMode::Remote { park }));
            }
        }
        self.retarget_modifiers();
        self.push_focus_status();
    }

    fn become_holder(&mut self, epoch: u64, at: Option<ScreenPos>) {
        #[cfg(any(target_os = "macos", test))]
        {
            self.control_peer = None;
        }
        if self.holder != self.me() && !self.keyboard_local() {
            self.cancel_caps();
        }
        let was_gap = self.gap.take().is_some();
        let me = self.me();
        let was_holder = self.holder == me;
        if !was_holder {
            self.drop_scroll_remainder();
        }
        self.epoch = epoch;
        self.holder = me;
        self.publish_lock_escape();
        self.local_mouse_hidden = false;
        self.last_pointer_source = None;
        self.unconfirmed_since = None;
        self.rejoin = false;
        self.enter_due = None;
        self.forget_edge_pressure();
        if !was_holder || was_gap {
            // 光标落点交给 backend 与模式切换一起原子地执行（先在隐藏状态下放到进入点、再切模式、再显示）：
            // 分开输出「注入 MoveTo」与「切模式」时，两者在不同的队列里执行，中间的物理移动会把光标拉回
            // 停靠点（屏幕中央），光标先在中央露出来、再从中央出发。
            match &at {
                Some(p) => self.out.push(Output::RestoreLocal { at: p.local }),
                None => self.out.push(Output::SetMode(CaptureMode::Local)),
            }
        } else if let Some(p) = &at {
            self.out.push(Output::Inject(InjectEvent::MoveTo { pos: p.local }));
        }
        if let Some(p) = at {
            self.pointer = Some(p);
        }
        self.exit_point = None;
        if was_gap {
            self.gap_resume_modifiers();
        } else {
            self.retarget_modifiers();
        }
        self.push_focus_status();
        self.restore_owner_pointer_lock();
    }

    /// 只在本机收回焦点（岛）：epoch 与组内焦点 `claim` 不变，光标回到离开本机时的位置。
    fn island(&mut self) {
        if self.holder == self.me() {
            return;
        }
        if self.fresh_join {
            self.follow_focus(self.epoch, self.me());
            return;
        }
        let at = self.exit_point.clone().or_else(|| self.pointer.clone());
        let epoch = self.epoch;
        self.become_holder(epoch, at);
    }

    /// 焦点变化后，把本机键盘仍按着的修饰键同步到新焦点机（「修饰键状态快照」）。
    /// 已按下的普通键不跟随（按下时的目标即抬起时的目标）。
    fn fn_mapping_enabled(&self) -> bool {
        self.cfg.os == Os::MacOS
            && self.input_transforms.get(&self.me()).is_some_and(|t| {
                [&t.macos.keyboard, &t.windows.keyboard]
                    .into_iter()
                    .chain(t.overrides.iter().filter_map(|o| o.keyboard.as_ref()))
                    .any(|k| {
                        k.preset == oink_foundation::input_transform::KeyPreset::Custom
                            && k.table.iter().any(|m| m.from == KeyCode::APPLE_FN)
                    })
            })
    }
    fn source_sync_modifier(&self, code: KeyCode) -> bool {
        code.is_modifier() || (code == KeyCode::APPLE_FN && self.fn_sync_held)
    }
    fn reconcile_passed_modifiers(&mut self) {
        if self.cfg.os != Os::Windows || !self.capture_available {
            return;
        }
        let candidates = self.keys.iter().fold(0u8, |mask, (code, targets)| {
            if code.is_modifier() && self.physical_keys.contains(code) && targets.contains(&Target::Local) {
                mask | (1 << (code.usage() - 0xe0))
            } else {
                mask
            }
        });
        if candidates == 0 {
            return;
        }
        let released = self
            .modifier_release_probe
            .as_ref()
            .map_or(0, |probe| probe(candidates))
            & candidates;
        for index in 0..8 {
            if released & (1 << index) == 0 {
                continue;
            }
            let code = KeyCode::keyboard(0xe0 + index);
            self.physical_keys.remove(&code);
            self.lock_escape_keys.remove(&code);
            self.pause_all_consumed.remove(&code);
            self.keyboard.retire_modifier(code);
            self.gap_input.modifiers.remove(&(self.me(), code));
            if let Some(targets) = self.keys.remove(&code) {
                // Release existing destinations before any new snapshot. A Local
                // target already has OS UP; never inject another native key edge.
                self.release_local_key(code, targets);
            }
        }
        if released != 0 {
            self.publish_lock_escape();
        }
    }

    fn retarget_modifiers(&mut self) {
        if self.keyboard_local() {
            return;
        }
        self.reconcile_passed_modifiers();
        if self.local_lock_escape_held() {
            // Escape is a hold, not a chord with an ordinary key. Mask the old
            // targets too: releasing a standalone Win/Alt after crossing must
            // not open Start or a menu on the departed screen.
            self.mask_menu_keys();
        }
        let me = self.me();
        let holder = self.holder;
        let mods: Vec<KeyCode> = self
            .keys
            .keys()
            .filter(|k| self.source_sync_modifier(**k))
            .copied()
            .collect();
        let mut menu_key = false;
        for code in mods {
            if code == KeyCode::APPLE_FN {
                // Fn's native Globe actions remain best-effort and may still run
                // locally. Only retire forwarded/injected outputs on departure;
                // the physical source flags and its native press stay untouched.
                let old = self.keys.remove(&code).unwrap_or_default();
                let (keep, depart): (Vec<_>, Vec<_>) = old.into_iter().partition(|t| {
                    *t == Target::Local
                        || *t == Target::Dropped
                        || *t
                            == if holder == me {
                                Target::LocalInjected
                            } else {
                                Target::Remote(holder)
                            }
                });
                self.release_local_key(code, depart);
                self.keys.insert(code, keep);
                // Returning home retires the remote modifier, without posting a
                // second native Fn press that could retrigger a Globe action.
                if holder == me {
                    continue;
                }
            }
            let ts = self.keys.get(&code).cloned().unwrap_or_default();
            let (device, os) = if holder == me {
                (me, self.cfg.os)
            } else {
                (holder, self.peers.get(&holder).map_or(Os::Other, |p| p.os))
            };
            if self
                .input_transforms
                .get(&me)
                .is_some_and(|t| t.resolve(device, os.as_str()).keyboard.map(code) == KeyCode::NONE)
            {
                continue;
            }
            if holder == me {
                if !ts.contains(&Target::Local) && !ts.contains(&Target::LocalInjected) {
                    self.target_key(me, code, true);
                    self.keys.entry(code).or_default().push(Target::LocalInjected);
                    menu_key |= opens_menu(code);
                }
            } else if !ts.contains(&Target::Remote(holder)) {
                self.send(holder, Message::Input(InputMsg::Key { code, pressed: true }));
                self.keys.entry(code).or_default().push(Target::Remote(holder));
                menu_key |= opens_menu(code);
            }
        }
        // 跟过去的 Alt / Win 在新焦点机上没有配上任何普通键：用户在那边直接松开时，Windows 会把它当作单独按了
        // 一下 Alt（激活菜单栏）/ Win（打开开始菜单）。补一次菜单遮罩键。
        if menu_key {
            if holder == me {
                self.inject_menu_mask();
            } else {
                self.send_menu_mask(holder);
            }
        }
    }

    /// 快捷键吞掉了普通键：按着的 Alt / Win 已经交给了某些目标，它们在那里只剩「按下、松开」，
    /// Windows 会当作单独按了一下 Alt / Win。在松开之前给每个这样的目标补一次菜单遮罩键。
    fn mask_menu_keys(&mut self) {
        let mut local = false;
        let mut remote = BTreeSet::new();
        for (code, ts) in &self.keys {
            if !opens_menu(*code) {
                continue;
            }
            for t in ts {
                match t {
                    Target::Local | Target::LocalInjected => local = true,
                    Target::Remote(d) => {
                        remote.insert(*d);
                    }
                    Target::Dropped => {}
                }
            }
        }
        if local {
            self.inject_menu_mask();
        }
        for d in remote {
            self.send_menu_mask(d);
        }
    }

    /// 在本机注入一次菜单遮罩键（只有 Windows 需要）。
    fn inject_menu_mask(&mut self) {
        if self.cfg.os != Os::Windows {
            return;
        }
        for pressed in [true, false] {
            self.out.push(Output::Inject(InjectEvent::Key {
                code: KeyCode::MENU_MASK,
                pressed,
            }));
        }
    }

    /// 给远端发一次菜单遮罩键（接收端按自己的系统决定注入还是忽略）。
    fn send_menu_mask(&mut self, to: DeviceId) {
        for pressed in [true, false] {
            self.send(
                to,
                Message::Input(InputMsg::Key {
                    code: KeyCode::MENU_MASK,
                    pressed,
                }),
            );
        }
    }

    /// 对端断开或心跳超时。
    fn peer_lost(&mut self, peer: DeviceId) {
        #[cfg(any(target_os = "macos", test))]
        if self.control_peer == Some(peer) {
            self.control_peer = None;
        }
        self.local_click_peer_lost(peer);
        if self.lock_escape_sources.remove(&peer) {
            self.lock_escape_changed();
        }
        self.forget_entry_protection(peer);
        self.cancel_caps_peer(peer);
        self.remote_volume_origins.remove(&peer);
        if self.locked_device() == Some(peer) {
            self.end_focus_lock();
        }
        self.gap_peer_lost(peer);
        self.diagnostic_log(line!(), "peer lost: releasing its keys and buttons", self.epoch);
        tracing::info!(?peer, "peer lost: releasing its keys and buttons");
        self.trail_peer_lost(peer);
        // Retire the drag first: releasing its left button here would drop it under the cursor.
        self.dnd_peer_lost(peer);
        // 目标端：释放它按下的一切，停止重复。
        self.release_origin(peer);
        // The input source may still be online when an intermediate forwarder is lost.
        // Release only paths owned by that peer; direct modifier snapshots can survive.
        let via_peer: Vec<_> = self
            .press_routes
            .iter()
            .filter(|(_, routes)| routes.contains(&peer))
            .map(|(key, _)| *key)
            .collect();
        for (origin, item) in via_peer {
            if self.forget_press_route(peer, origin, item) {
                self.release_press(origin, item);
            }
        }
        // 转发表：它发起的按下补发抬起；发往它的无法送达，丢弃。
        let from_peer: Vec<((DeviceId, HeldItem), DeviceId)> = self
            .forwarded
            .iter()
            .filter(|((o, _), _)| *o == peer)
            .map(|(k, v)| (*k, *v))
            .collect();
        for ((o, item), dst) in from_peer {
            self.forwarded.remove(&(o, item));
            self.press_routes.remove(&(o, item));
            self.send(dst, forwarded_release(self.admitted_boots[&o], item));
        }
        self.forwarded.retain(|key, dst| {
            if *dst == peer {
                self.press_routes.remove(key);
                false
            } else {
                true
            }
        });
        self.forwarded_sync
            .retain(|(origin, dst)| *origin != peer && *dst != peer);
        self.scroll_fwd.retain(|o, route| *o != peer && route.target != peer);
        self.gesture_fwd.retain(|o, dst| *o != peer && *dst != peer);
        // 源端：发往它的按键抬起时静默吞掉。
        for ts in self.keys.values_mut() {
            for t in ts.iter_mut() {
                if *t == Target::Remote(peer) {
                    *t = Target::Dropped;
                }
            }
        }
        for t in self.buttons.values_mut() {
            if *t == Target::Remote(peer) {
                *t = Target::Dropped;
            }
        }
        if self.scroll_target.is_some_and(|r| r.target == Target::Remote(peer)) {
            self.scroll_target = None;
        }
        if self.gesture_lock == Some(Target::Remote(peer)) {
            // 手势剩下的阶段吞掉：半个手势不交给本机。
            self.gesture_lock = Some(Target::Dropped);
        }
        // 焦点在它那里：收回焦点，光标回到离开本机时的位置（epoch、组内焦点不变，不影响其他设备；岛）。
        if self.holder == peer {
            self.island();
            self.rejoin = true;
        }
    }

    // ================= 辅助 =================

    fn me(&self) -> DeviceId {
        self.cfg.device
    }

    fn sync_step(&self) -> u64 {
        // Only the relative-total repair uses this local timer.
        // The ordinary focus/game/held snapshots have no router send deadline.
        if self.sync_seq.is_multiple_of(RELATIVE_SYNC_EVERY)
            && self.keys.is_empty()
            && self.buttons.is_empty()
            && self.forwarded.is_empty()
            && !self.game_mode().active
        {
            RELATIVE_SYNC_EVERY
        } else {
            1
        }
    }
    fn sync_deadline(&self) -> Option<Micros> {
        if !self.game_mode().active {
            return None;
        }
        self.next_sync
            .map(|at| at + (self.sync_step() - 1) * self.interval_us())
    }
    fn interval_us(&self) -> Micros {
        u64::from(self.cfg.settings.heartbeat_interval_ms.max(1)) * 1000
    }

    fn timeout_us(&self) -> Micros {
        u64::from(
            self.cfg
                .settings
                .heartbeat_timeout_ms
                .max(crate::config::MIN_HEARTBEAT_TIMEOUT_MS),
        ) * 1000
    }

    fn reachable(&self, d: DeviceId) -> bool {
        d == self.me() || self.peers.get(&d).is_some_and(|p| p.connected)
    }

    /// Input-session readiness, independent of geometry or display facts.
    /// Screen destinations come from layout queries; focus gossip is membership state.
    fn input_ready(&self, d: DeviceId) -> bool {
        d == self.me()
            || self
                .peers
                .get(&d)
                .is_some_and(|p| p.connected && p.sharing && p.focus_ready)
    }

    /// 在线设备：本机 + 已连接、心跳正常、没有暂停共享的对端。
    fn online_set(&self) -> BTreeSet<DeviceId> {
        let mut s: BTreeSet<DeviceId> = self
            .peers
            .iter()
            .filter(|(_, p)| p.connected && p.sharing && p.focus_ready)
            .map(|(d, _)| *d)
            .collect();
        s.insert(self.me());
        s
    }

    /// Local input readiness, independent of the configuration topology snapshot.
    pub fn input_online(&self) -> BTreeSet<DeviceId> {
        self.online_set()
    }

    fn current_target(&self) -> Target {
        if self.holder == self.me() {
            Target::Local
        } else {
            Target::Remote(self.holder)
        }
    }

    fn handoff_blocked(&self) -> bool {
        self.cfg.settings.button_handoff == ButtonHandoff::Block
            && (!self.button_refs.is_empty()
                || self.buttons.values().any(|t| *t == Target::Local)
                // Native return withholds UP until Resume completes. Its DOWN
                // still blocks ordinary focus changes and can start a new probe.
                || self.dnd_returning_left(None)
                // 正在把拖拽交出去：左键已由平台抬起，但移交要等本机的拖拽结束。
                || self.dnd_leaving())
    }

    /// 通往其他设备的边是墙：拖动中（`handoff_blocked`）、锁定当前焦点、共享暂停。
    fn leave_blocked(&self) -> bool {
        (self.game_mode().active && !self.pointer_lock_escape_held())
            || (self.locked() && !self.pointer_lock_escape_held())
            || self.system_clip_blocks_exit()
            || self.paused
            || self.handoff_blocked()
    }

    #[cfg(any(target_os = "macos", test))]
    fn starts_control(input: &InputMsg) -> bool {
        match input {
            InputMsg::Key { pressed, .. } | InputMsg::Button { pressed, .. } | InputMsg::CapsKey { pressed, .. } => {
                *pressed
            }
            InputMsg::Motion { dx, dy, .. } => *dx != 0. || *dy != 0.,
            InputMsg::Gesture { gesture, .. } => !gesture.ends(),
            InputMsg::TouchpadContacts(frame) => !frame.phase.ends(),
            InputMsg::KeyRepeat { .. } | InputMsg::Scroll { .. } | InputMsg::RelativeMotion { .. } => true,
            _ => false,
        }
    }

    fn send(&mut self, to: DeviceId, msg: Message) {
        if self.fully_paused {
            return;
        }
        if !self.peers.get(&to).is_some_and(|p| p.connected) {
            return;
        }
        #[cfg(any(target_os = "macos", test))]
        if to == self.holder
            && self.last_pointer_source == Some(self.me())
            && let Message::Input(input) = &msg
            && Self::starts_control(input)
        {
            self.control_peer = Some(to);
        }
        let delivery = match &msg {
            Message::Input(i) if i.is_datagram() => Delivery::Datagram,
            _ => Delivery::Reliable,
        };
        self.out.push(Output::Send { to, msg, delivery });
    }

    fn broadcast(&mut self, msg: Message) {
        let peers: Vec<DeviceId> = self
            .peers
            .iter()
            .filter(|(_, p)| p.connected)
            .map(|(d, _)| *d)
            .collect();
        for d in peers {
            self.send(d, msg.clone());
        }
    }

    fn new_focus_scope(&self) -> FocusScope {
        let mut members = vec![(self.me(), self.session)];
        members.extend(
            self.peers
                .iter()
                .filter_map(|(id, peer)| peer.session.map(|s| (*id, s))),
        );
        // A handoff and its target's lock can reach a third peer in either
        // order. They must describe the same claim when the incarnations match:
        // Keep the proof deterministic, including vector order.
        members.sort_unstable_by_key(|(device, _)| *device);
        FocusScope { members }
    }

    fn scope_allows(&self, scope: Option<&FocusScope>, holder: DeviceId) -> bool {
        let Some(scope) = scope else {
            return false;
        };
        if !scope.members.contains(&(self.me(), self.session)) {
            return false;
        }
        if holder == self.me() {
            return true;
        }
        self.peers
            .get(&holder)
            .and_then(|p| p.session)
            .is_some_and(|session| scope.members.contains(&(holder, session)))
    }

    fn send_focus_state(&mut self, peer: DeviceId) {
        for msg in self.local_click_repair(peer) {
            self.send(peer, msg);
        }
        let msg = ControlMsg::FocusState {
            lock_state: self.focus_lock.clone(),
            epoch: self.epoch,
            holder: self.claim,
            scope: self.focus_scope.clone(),
            session: Some(self.session),
        };
        self.send(peer, Message::Control(msg));
    }

    fn send_motion(&mut self, dx: f64, dy: f64) {
        self.motion_seq += 1;
        let msg = InputMsg::Motion {
            seq: self.motion_seq,
            dx,
            dy,
        };
        self.send(self.holder, Message::Input(msg));
    }

    fn send_state_sync(&mut self) {
        self.sync_lock_escape();
        self.send_relative_total();
        self.sync_seq += 1;
    }

    /// Latest self-healing I0 records. The adapter registers these in memory;
    /// only the network heartbeat writes them, every four pulses (2 seconds).
    /// Immediate focus/game/input changes continue through ordinary outputs.
    pub fn heartbeat_messages(&self, peer: DeviceId) -> Vec<Message> {
        if self.fully_paused || !self.peers.get(&peer).is_some_and(|p| p.connected) {
            return Vec::new();
        }
        let mut messages = self.local_click_repair(peer);
        if self.holder == self.me() && self.claim == self.me() {
            messages.push(self.input_game_state());
        }
        messages.push(Message::Control(ControlMsg::FocusState {
            lock_state: self.focus_lock.clone(),
            epoch: self.epoch,
            holder: self.claim,
            scope: self.focus_scope.clone(),
            session: Some(self.session),
        }));
        let mut keys: Vec<_> = self
            .keys
            .iter()
            .filter(|(_, targets)| targets.contains(&Target::Remote(peer)))
            .map(|(k, _)| *k)
            .collect();
        if self.caps_press.is_some_and(|c| c.held_on(peer)) {
            keys.push(KeyCode::CAPS_LOCK);
        }
        let mut buttons: Vec<_> = self
            .buttons
            .iter()
            .filter(|(_, target)| **target == Target::Remote(peer))
            .map(|(b, _)| *b)
            .collect();
        for (&(origin, item), &dst) in &self.forwarded {
            if origin == self.me() && dst == peer {
                match item {
                    HeldItem::Key(key) if !keys.contains(&key) => keys.push(key),
                    HeldItem::Button(button) if !buttons.contains(&button) => buttons.push(button),
                    _ => {}
                }
            }
        }
        keys.sort_unstable();
        messages.push(Message::Input(InputMsg::HeldSync { keys, buttons }));
        // Keep empty forwarding routes: a lost forwarded UP must heal too.
        for &(origin, dst) in &self.forwarded_sync {
            if origin == self.me() || dst != peer {
                continue;
            }
            let mut keys = Vec::new();
            let mut buttons = Vec::new();
            for (&(source, item), &target) in &self.forwarded {
                if source == origin && target == peer {
                    match item {
                        HeldItem::Key(k) => keys.push(k),
                        HeldItem::Button(b) => buttons.push(b),
                    }
                }
            }
            keys.sort_unstable();
            messages.push(Message::Input(InputMsg::Forwarded {
                origin: self.admitted_boots[&origin],
                hops: 1,
                msg: Box::new(InputMsg::HeldSync { keys, buttons }),
            }));
        }
        messages
    }

    fn push_focus_status(&mut self) {
        self.refresh_windows_locks();
        self.reset_game_focus();
        let info = self.focus();
        self.out.push(Output::Status(StatusEvent::Focus(info)));
    }

    /// 本机全局坐标 `p` 所在的显示器；不在任何显示器内时取指针当前所在的显示器。
    fn locate(&self, p: Point) -> Option<(String, Rect)> {
        if let Some(d) = self.displays.iter().find(|d| d.bounds.contains(p)) {
            return Some((d.key.clone(), d.bounds));
        }
        let cur = self.pointer.as_ref().map(|q| q.screen.display.as_str());
        self.displays
            .iter()
            .find(|d| Some(d.key.as_str()) == cur)
            .or_else(|| self.displays.first())
            .map(|d| (d.key.clone(), d.bounds))
    }

    /// 焦点在远端时本机光标停靠的位置：参考屏中央。
    fn park_point(&self) -> Point {
        let key = self.ref_display.as_deref();
        self.displays
            .iter()
            .find(|d| Some(d.key.as_str()) == key)
            .or_else(|| self.displays.first())
            .map_or(Point::default(), |d| d.bounds.center())
    }

    fn display_reference_per_native_unit(&self, key: &str) -> f64 {
        let id = ScreenId::new(self.me(), key);
        self.layout
            .source_reference_per_native_unit(&id)
            .or_else(|| {
                self.displays
                    .iter()
                    .find(|d| d.key == key)
                    .and_then(|d| d.reference_per_native_unit())
            })
            .filter(|v| *v > 0.0)
            .unwrap_or(self.cfg.settings.fallback_reference_per_native_unit)
    }

    /// 本机作为源时，本机单位 → 视平面 plane 的系数（参考屏）。
    fn reference_per_native_unit(&self) -> f64 {
        let key = self
            .cfg
            .settings
            .fixed_reference_display
            .as_deref()
            .or(self.ref_display.as_deref())
            .or_else(|| self.pointer.as_ref().map(|p| p.screen.display.as_str()))
            .or_else(|| self.displays.first().map(|d| d.key.as_str()));
        match key {
            Some(k) => self.display_reference_per_native_unit(k),
            None => self.cfg.settings.fallback_reference_per_native_unit,
        }
    }

    fn pointer_reference_per_native_unit(&self) -> f64 {
        match &self.pointer {
            Some(p) => self.display_reference_per_native_unit(&p.screen.display),
            None => self.reference_per_native_unit(),
        }
    }

    /// 被墙挡住的一步：移到 `to`，同时给出这一步没被裁剪时的位移（手部 plane 换成 `to` 所在屏幕的本机单位）。
    fn pushed_move(&self, to: &ScreenPos, dx: f64, dy: f64, source: DeviceId) -> InjectEvent {
        let k = self.display_reference_per_native_unit(&to.screen.display)
            / self.layout.remote_pointer_gain(&to.screen, source);
        InjectEvent::MoveToWithDelta {
            pos: to.local,
            dx: dx / k,
            dy: dy / k,
        }
    }

    fn exit_normal(&self, from: &ScreenPos, delta: (f64, f64)) -> Option<(f64, f64)> {
        self.exit_edge(from, delta).map(|edge| edge.normal)
    }

    /// 在当前屏幕内移动并裁剪到屏幕边缘（不能移交时用）。
    fn clamp_move(&self, from: &ScreenPos, dx: f64, dy: f64, source: DeviceId) -> Option<ScreenPos> {
        let gain = self.layout.remote_pointer_gain(&from.screen, source);
        let plane = self.layout.to_plane(from)?;
        let local = self
            .layout
            .from_plane(&from.screen, Point::new(plane.x + dx * gain, plane.y + dy * gain))?;
        let bounds = self.displays.iter().find(|d| d.key == from.screen.display)?.bounds;
        Some(ScreenPos::new(from.screen.clone(), bounds.clamp(local)))
    }
}

/// 组内焦点的先后：`epoch` 大的新；`epoch` 相同（两台设备在同一 epoch 上各自移交了焦点）时
/// 设备 ID 大的胜出，所有设备按同一规则得到同一结果。`epoch` 为 0（还没有发生过移交）时不比较。
fn claim_newer(a: (u64, DeviceId), b: (u64, DeviceId)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.0 > 0 && a.1 > b.1)
}

/// 单独按下又松开时 Windows 会有反应的修饰键：Alt（激活菜单栏）、Win（开始菜单）。
fn opens_menu(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::LEFT_ALT | KeyCode::RIGHT_ALT | KeyCode::LEFT_GUI | KeyCode::RIGHT_GUI
    )
}

fn disposition_for(pass: bool) -> Disposition {
    if pass { Disposition::Pass } else { Disposition::Swallow }
}

/// 转发自动重复的键：键盘页除修饰键与 Caps Lock 之外的键，以及 Consumer 页（音量按住时系统重复）。
fn repeatable(code: KeyCode) -> bool {
    match code.page() {
        KeyCode::PAGE_KEYBOARD => !code.is_modifier() && code != KeyCode::CAPS_LOCK,
        KeyCode::PAGE_CONSUMER => true,
        _ => false,
    }
}

fn forwarded_release(origin: oink_foundation::session::Boot, item: HeldItem) -> Message {
    let msg = match item {
        HeldItem::Key(code) => InputMsg::Key { code, pressed: false },
        HeldItem::Button(button) => InputMsg::Button { button, pressed: false },
    };
    Message::Input(InputMsg::Forwarded {
        origin,
        hops: 1,
        msg: Box::new(msg),
    })
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod volume_tests;

#[cfg(test)]
mod scroll_tests;

#[cfg(test)]
mod transform_tests;

#[cfg(test)]
mod brightness_tests;

#[cfg(test)]
mod crossing_resistance_tests;
#[cfg(test)]
mod trigger_tests;

#[cfg(test)]
mod corner_tests;

impl Router {
    fn crossing_uses_zone(&self, from: &ScreenPos, delta: (f64, f64), local: bool) -> bool {
        let hand = if local {
            if let Some(t) = self.layout.gap_topology() {
                let id = oink_display::layout::ScreenId::new(from.screen.device, from.screen.display.clone());
                let Some(s) = t.screen(&id) else {
                    return false;
                };
                let (sx, sy) = s.physical_scale();
                let gain = t.plane_gain(&id).unwrap();
                (delta.0 * sx / gain, delta.1 * sy / gain)
            } else {
                return false;
            }
        } else {
            delta
        };
        let source = if local {
            self.me()
        } else {
            self.last_pointer_source.unwrap_or(self.me())
        };
        self.layout
            .first_portal_from_source(from, hand, source)
            .is_some_and(|p| p.trigger_zone)
    }
}

#[cfg(test)]
mod local_modes_tests;

#[cfg(test)]
mod caps_tests;

#[cfg(test)]
mod held_sync_tests;
#[cfg(test)]
mod periodic_tests;

#[cfg(test)]
mod target_cursor_sync_tests;

#[cfg(test)]
mod mouse_hotkey_tests;

mod mouse_hotkeys;
