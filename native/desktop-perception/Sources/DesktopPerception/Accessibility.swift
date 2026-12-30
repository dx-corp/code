import AppKit
import ApplicationServices
import CryptoKit

/// One element of the frontmost window, as the model and the local resolver see it.
public struct AXNode: Codable, Equatable, Sendable {
    public var id: String
    public var role: String
    public var subrole: String?
    public var label: String?
    public var value: String?
    public var frame: Box?
    public var enabled: Bool
    public var focused: Bool
    public var actions: [String]
}

public struct AXSnapshot: Codable, Equatable, Sendable {
    public var pid: Int32
    public var bundleID: String?
    public var app: String?
    public var window: String?
    public var windowFrame: Box?
    public var focusedID: String?
    public var nodes: [AXNode]
    /// True when the tree is thin (canvas, web content, images): pixels matter more.
    public var sparse: Bool
    /// The requested replacement matched the original field in the original window.
    public var valueVerified: Bool?
}

private func attribute<T>(_ element: AXUIElement, _ name: String) -> T? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
    return value as? T
}

private func frameOf(_ element: AXUIElement) -> Box? {
    guard let position: AXValue = attribute(element, kAXPositionAttribute),
          let size: AXValue = attribute(element, kAXSizeAttribute)
    else { return nil }
    var point = CGPoint.zero, extent = CGSize.zero
    AXValueGetValue(position, .cgPoint, &point)
    AXValueGetValue(size, .cgSize, &extent)
    guard extent.width >= 1, extent.height >= 1 else { return nil }
    return Box(CGRect(origin: point, size: extent))
}

private func text(_ value: Any?) -> String? {
    guard let string = value as? String else { return nil }
    let trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    return trimmed.count > 160 ? String(trimmed.prefix(160)) + "…" : trimmed
}

private let actionable: Set<String> = [
    "AXButton", "AXMenuItem", "AXMenuBarItem", "AXCheckBox", "AXRadioButton", "AXPopUpButton",
    "AXTextField", "AXTextArea", "AXSearchField", "AXComboBox", "AXLink", "AXRow", "AXCell",
    "AXTab", "AXSlider", "AXDisclosureTriangle", "AXIncrementor", "AXMenuButton", "AXSwitch",
]

// The helper keeps opaque AX identities on this Mac. Two windows can have
// identical names, bounds and element paths, even inside the same process.
struct ActionTarget<Handle: Equatable> {
    let pid: Int32
    let window: Handle?
    let title: String?
    let frame: Box?
    let focused: Handle?

    func permits(_ kind: String, current: Self, point: CGPoint?) -> Bool {
        guard pid == current.pid, window == current.window, title == current.title else { return false }
        if kind == "activate" { return true }
        guard window != nil else { return false }
        if kind == "type" && focused == nil { return false }
        if kind == "type" || kind == "key" {
            guard focused == current.focused else { return false }
        }
        if kind == "click" || kind == "scroll" {
            guard let point, let frame, frame == current.frame, frame.rect.contains(point) else { return false }
        }
        return true
    }
}

// A field can accept an AX request without keeping the replacement. Retain
// only a digest of the requested text until the next snapshot or stop.
struct FieldReplacement<Handle: Equatable> {
    let id: String
    private let target: ActionTarget<Handle>
    private let field: Handle
    private let digest: SHA256.Digest

    init(target: ActionTarget<Handle>, id: String, field: Handle, text: String) {
        self.target = target
        self.id = id
        self.field = field
        digest = SHA256.hash(data: Data(text.utf8))
    }

    func matches(in current: ActionTarget<Handle>, field: Handle, value: Any?) -> Bool {
        guard self.field == field, target.permits("set_value", current: current, point: nil),
              let actual = value as? String else { return false }
        return SHA256.hash(data: Data(actual.utf8)) == digest
    }
}

private func readTarget(_ app: NSRunningApplication) -> ActionTarget<AXUIElement> {
    let root = AXUIElementCreateApplication(app.processIdentifier)
    AXUIElementSetMessagingTimeout(root, 0.25)
    let window: AXUIElement? = attribute(root, kAXFocusedWindowAttribute) ?? attribute(root, kAXMainWindowAttribute)
    return ActionTarget(
        pid: app.processIdentifier, window: window,
        title: window.flatMap { attribute($0, kAXTitleAttribute) as String? },
        frame: window.flatMap(frameOf), focused: attribute(root, kAXFocusedUIElementAttribute))
}

/// Reads the frontmost app's focused window. The element handles stay here,
/// keyed by id, so an action names an element instead of a pixel.
public final class AccessibilityReader {
    public let maxNodes: Int
    public let maxDepth: Int
    private var elements: [String: AXUIElement] = [:]
    private var target: ActionTarget<AXUIElement>?
    private var replacement: FieldReplacement<AXUIElement>?
    public private(set) var generation = 0

    public init(maxNodes: Int = 350, maxDepth: Int = 14) {
        self.maxNodes = maxNodes; self.maxDepth = maxDepth
    }

    public static var trusted: Bool { AXIsProcessTrusted() }

    public func element(_ id: String) -> AXUIElement? { elements[id] }

    /// The app the person is working in: the frontmost one, or, while the
    /// host's own bar is in front, the app that was in front before it.
    public static func workingApp(excluding ownPID: Int32, previous: NSRunningApplication?) -> NSRunningApplication? {
        if let front = NSWorkspace.shared.frontmostApplication, front.processIdentifier != ownPID { return front }
        return previous.flatMap { $0.isTerminated ? nil : $0 }
    }

    public func clearTarget() {
        target = nil
        replacement = nil
        elements.removeAll()
    }

    /// Recheck immediately before input. Pointer input can also hit another
    /// app or panel covering the original window without changing its focus.
    public func permits(_ kind: String, in app: NSRunningApplication?, at point: CGPoint? = nil) -> Bool {
        guard let target, let app, !app.isTerminated, app.processIdentifier == target.pid,
              target.permits(kind, current: readTarget(app), point: point) else { return false }
        if let point {
            var hit: AXUIElement?
            guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success,
                  let hit, let window = target.window,
                  hit == window || (attribute(hit, kAXWindowAttribute) as AXUIElement?) == window
            else { return false }
        }
        // Only activation may move focus from the assistant bar to the app.
        return kind == "activate" || app.isActive
    }

    public func snapshot(of app: NSRunningApplication?) -> AXSnapshot? {
        snapshot(of: app, selected: nil)
    }

    public func snapshot(of selected: SelectedWindow) -> AXSnapshot? {
        snapshot(of: selected.app, selected: selected)
    }

    private func snapshot(of app: NSRunningApplication?, selected: SelectedWindow?) -> AXSnapshot? {
        // Only the very next observation can confirm a successful set_value.
        let check = replacement
        clearTarget()
        guard let app else { return nil }
        let observed: ActionTarget<AXUIElement>
        if let selected {
            guard let box = selected.bounds else { return nil }
            let root = AXUIElementCreateApplication(app.processIdentifier)
            AXUIElementSetMessagingTimeout(root, 0.25)
            let windows: [AXUIElement] = attribute(root, kAXWindowsAttribute) ?? []
            let matches = windows.filter { frameOf($0) == box }
            let candidate = matches.count == 1 ? matches[0] : nil
            let title = candidate.flatMap { attribute($0, kAXTitleAttribute) as String? }
            let window = selected.identifiesAccessibilityWindow(box, title: title) ? candidate : nil
            observed = ActionTarget(pid: app.processIdentifier, window: window,
                                    title: window.flatMap { attribute($0, kAXTitleAttribute) as String? },
                                    frame: box, focused: nil)
        } else {
            observed = readTarget(app)
        }
        target = observed
        let window = observed.window
        let focused = observed.focused
        generation += 1
        var nodes: [AXNode] = []
        var focusedID: String?
        var labelled = 0
        var valueVerified: Bool? = check == nil ? nil : false

        func visit(_ element: AXUIElement, _ id: String, _ depth: Int) {
            guard nodes.count < maxNodes, depth <= maxDepth else { return }
            if selected != nil {
                // Some AX trees link to windows and UI outside their subtree.
                guard element == window || (attribute(element, kAXWindowAttribute) as AXUIElement?) == window else { return }
            }
            let role: String = attribute(element, kAXRoleAttribute) ?? "AXUnknown"
            let label = text(attribute(element, kAXTitleAttribute) as String?)
                ?? text(attribute(element, kAXDescriptionAttribute) as String?)
                ?? text(attribute(element, kAXHelpAttribute) as String?)
            let rawValue: Any? = attribute(element, kAXValueAttribute) as CFTypeRef?
            // Compare before trimming or shortening the display value. Only
            // the result leaves this helper in addition to the usual snapshot.
            if let check, check.id == id {
                valueVerified = check.matches(in: observed, field: element, value: rawValue)
            }
            let value = text(rawValue) ?? (rawValue as? NSNumber).map { $0.stringValue }
            let isFocused = focused.map { CFEqual($0, element) } ?? false
            var names: CFArray?
            AXUIElementCopyActionNames(element, &names)
            let actions = (names as? [String] ?? []).filter { !$0.hasPrefix("AXShowMenu") || role == "AXMenuButton" }
            let keep = label != nil || value != nil || actionable.contains(role) || isFocused
            if keep {
                let frame = frameOf(element)
                if selected.map({ _ in
                    frame.flatMap { observed.frame?.rect.contains($0.rect) } == true
                }) ?? (frame != nil || isFocused) {
                    elements[id] = element
                    if label != nil || value != nil { labelled += 1 }
                    if isFocused { focusedID = id }
                    nodes.append(AXNode(
                        id: id, role: role, subrole: attribute(element, kAXSubroleAttribute),
                        label: label, value: role == "AXStaticText" && label == nil ? value : (role.hasSuffix("Text") ? nil : value),
                        frame: frame, enabled: attribute(element, kAXEnabledAttribute) ?? true,
                        focused: isFocused, actions: actions))
                }
            }
            let children: [AXUIElement] = attribute(element, kAXVisibleChildrenAttribute)
                ?? attribute(element, kAXChildrenAttribute) ?? []
            for (index, child) in children.enumerated() {
                if nodes.count >= maxNodes { break }
                visit(child, "\(id).\(index)", depth + 1)
            }
        }
        if let window { visit(window, "w", 0) }
        if let focused, nodes.isEmpty {
            visit(focused, "f", 0)
        }
        if let selected, selected.bounds != observed.frame {
            clearTarget()
            return nil
        }
        return AXSnapshot(
            pid: app.processIdentifier, bundleID: app.bundleIdentifier, app: app.localizedName,
            window: text(observed.title),
            windowFrame: observed.frame, focusedID: focusedID, nodes: nodes,
            sparse: labelled < 6, valueVerified: valueVerified)
    }

    /// Resolve the actual scroll area hit by the pointer and require its live
    /// numeric vertical position. Only the same scrollbar can verify a scroll.
    func verticalScrollbar(in selected: SelectedWindow, at point: CGPoint) -> (AXUIElement, Double)? {
        let root = AXUIElementCreateApplication(selected.app.processIdentifier)
        AXUIElementSetMessagingTimeout(root, 0.25)
        guard let target, let window = target.window, let frame = target.frame, selected.allowsInput,
              (attribute(root, kAXFocusedWindowAttribute) as AXUIElement?) == window,
              selected.identifiesAccessibilityWindow(frame, title: target.title),
              target.permits("scroll", current: readTarget(selected.app), point: point) else { return nil }
        var hit: AXUIElement?
        guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &hit) == .success else { return nil }
        for _ in 0..<maxDepth {
            guard let element = hit, element != window,
                  (attribute(element, kAXWindowAttribute) as AXUIElement?) == window else { return nil }
            if (attribute(element, kAXRoleAttribute) as String?) == "AXScrollArea" {
                guard let bar: AXUIElement = attribute(element, kAXVerticalScrollBarAttribute),
                      (attribute(bar, kAXWindowAttribute) as AXUIElement?) == window,
                      let value: NSNumber = attribute(bar, kAXValueAttribute), value.doubleValue.isFinite else { return nil }
                return (bar, value.doubleValue)
            }
            hit = attribute(element, kAXParentAttribute)
        }
        return nil
    }

    /// Press an element through its own action, never by a guessed pixel.
    public func press(_ id: String) -> Bool {
        guard let element = elements[id] else { return false }
        for action in [kAXPressAction, kAXConfirmAction, kAXPickAction] {
            if AXUIElementPerformAction(element, action as CFString) == .success { return true }
        }
        return false
    }

    public func setValue(_ id: String, _ value: String) -> Bool {
        replacement = nil
        guard let target, let element = elements[id] else { return false }
        AXUIElementSetAttributeValue(element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        guard AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, value as CFString) == .success
        else { return false }
        replacement = FieldReplacement(target: target, id: id, field: element, text: value)
        return true
    }

    public func focus(_ id: String) -> Bool {
        guard let element = elements[id] else { return false }
        return AXUIElementSetAttributeValue(element, kAXFocusedAttribute as CFString, kCFBooleanTrue) == .success
    }

    public func frame(_ id: String) -> Box? { elements[id].flatMap(frameOf) }
}
