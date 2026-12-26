import AppKit
#if compiler(>=6.0)
import SwiftUI
#endif

// NSWindow.performDrag(with:) requires the original mouse-down event. For
// direct touches use the system's window gesture on a transparent sibling of
// WKWebView, so web scrolling and mouse emulation do not compete for this drag.
typealias TitleHit = @convention(c) (UnsafeRawPointer, Double, Double, Double) -> Bool
typealias TitleBegin = @convention(c) (UnsafeRawPointer) -> UInt64
typealias TitleFinish = @convention(c) (UnsafeRawPointer, UInt64, Bool) -> Void

// WindowDragGesture was added in the macOS 15 SDK (Xcode 16).
#if compiler(>=6.0)
@available(macOS 27, *)
private final class TitleHost: NSHostingView<TitleSurface> {
    override func hitTest(_ point: NSPoint) -> NSView? {
        // Decide at the initial hit test, never from the current event of a
        // later gesture action (which can be unrelated to the original input).
        guard NSApp.currentEvent?.type == .directTouch, let window,
              window.isKeyWindow, !window.styleMask.contains(.fullScreen),
              let parent = superview else { return nil }
        let p = convert(point, from: parent)
        let y = isFlipped ? p.y - bounds.minY : bounds.maxY - p.y
        guard rootView.hit(Unmanaged.passUnretained(window).toOpaque(), p.x - bounds.minX, y, bounds.width)
        else { return nil }
        return super.hitTest(point)
    }
}

@available(macOS 27, *)
private final class DragToken {
    var value: UInt64 = 0
}

@available(macOS 27, *)
private struct TitleSurface: View {
    let owner: UnsafeRawPointer
    let hit: TitleHit
    let begin: TitleBegin
    let finish: TitleFinish
    let token: DragToken
    @GestureState private var moving: Bool

    init(owner: UnsafeRawPointer, hit: @escaping TitleHit, begin: @escaping TitleBegin, finish: @escaping TitleFinish) {
        self.owner = owner
        self.hit = hit
        self.begin = begin
        self.finish = finish
        let token = DragToken()
        self.token = token
        // SwiftUI resets gesture state on cancellation as well as success.
        // Let onEnded mark a normal release first. The generation prevents a
        // stale reset from undoing a subsequent drag or a committed tile.
        _moving = GestureState(wrappedValue: false, reset: { _, _ in
            let generation = token.value
            guard generation != 0 else { return }
            DispatchQueue.main.async { finish(owner, generation, false) }
        })
    }

    var body: some View {
        Color.clear
            .contentShape(Rectangle())
            .gesture(WindowDragGesture().updating($moving) { _, active, _ in
                if !active {
                    token.value = begin(owner)
                    active = true
                }
            }.onEnded { _ in
                finish(owner, token.value, true)
            })
            .accessibilityHidden(true)
    }
}

#endif

// The public gesture exists since macOS 15. Only 27+ has display touch.
// No SDK 27 symbols are needed when building with an earlier Xcode.
@_cdecl("oink_install_title_touch")
@MainActor
func installTitleTouch(_ raw: UnsafeRawPointer, _ hit: @escaping TitleHit,
                       _ begin: @escaping TitleBegin, _ finish: @escaping TitleFinish) {
    #if compiler(>=6.0)
    guard #available(macOS 27, *) else { return }
    let web = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue()
    guard let window = web.window, let parent = web.superview else { return }
    let host = TitleHost(rootView: TitleSurface(owner: Unmanaged.passUnretained(window).toOpaque(),
                                               hit: hit, begin: begin, finish: finish))
    host.sizingOptions = []
    host.safeAreaRegions = []
    host.frame = web.frame
    host.autoresizingMask = [.width, .height]
    parent.addSubview(host, positioned: .above, relativeTo: web)
    #endif
}
