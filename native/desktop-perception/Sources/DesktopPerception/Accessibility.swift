import AppKit
import ApplicationServices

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

/// Reads the frontmost app's focused window. The element handles stay here,
/// keyed by id, so an action names an element instead of a pixel.
public final class AccessibilityReader {
    public let maxNodes: Int
    public let maxDepth: Int
    private var elements: [String: AXUIElement] = [:]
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

    public func snapshot(of app: NSRunningApplication?) -> AXSnapshot? {
        guard let app else { return nil }
        let root = AXUIElementCreateApplication(app.processIdentifier)
        AXUIElementSetMessagingTimeout(root, 0.25)
        let window: AXUIElement? = attribute(root, kAXFocusedWindowAttribute) ?? attribute(root, kAXMainWindowAttribute)
        let focused: AXUIElement? = attribute(root, kAXFocusedUIElementAttribute)
        generation += 1
        elements = [:]
        var nodes: [AXNode] = []
        var focusedID: String?
        var labelled = 0

        func visit(_ element: AXUIElement, _ id: String, _ depth: Int) {
            guard nodes.count < maxNodes, depth <= maxDepth else { return }
            let role: String = attribute(element, kAXRoleAttribute) ?? "AXUnknown"
            let label = text(attribute(element, kAXTitleAttribute) as String?)
                ?? text(attribute(element, kAXDescriptionAttribute) as String?)
                ?? text(attribute(element, kAXHelpAttribute) as String?)
            let rawValue: Any? = attribute(element, kAXValueAttribute) as CFTypeRef?
            let value = text(rawValue) ?? (rawValue as? NSNumber).map { $0.stringValue }
            let isFocused = focused.map { CFEqual($0, element) } ?? false
            var names: CFArray?
            AXUIElementCopyActionNames(element, &names)
            let actions = (names as? [String] ?? []).filter { !$0.hasPrefix("AXShowMenu") || role == "AXMenuButton" }
            let keep = label != nil || value != nil || actionable.contains(role) || isFocused
            if keep {
                let frame = frameOf(element)
                if frame != nil || isFocused {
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
        if let menu: AXUIElement = attribute(root, kAXFocusedUIElementAttribute), nodes.isEmpty {
            visit(menu, "f", 0)
        }
        return AXSnapshot(
            pid: app.processIdentifier, bundleID: app.bundleIdentifier, app: app.localizedName,
            window: window.flatMap { text(attribute($0, kAXTitleAttribute) as String?) },
            windowFrame: window.flatMap(frameOf), focusedID: focusedID, nodes: nodes,
            sparse: labelled < 6)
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
        guard let element = elements[id] else { return false }
        AXUIElementSetAttributeValue(element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        return AXUIElementSetAttributeValue(element, kAXValueAttribute as CFString, value as CFString) == .success
    }

    public func focus(_ id: String) -> Bool {
        guard let element = elements[id] else { return false }
        return AXUIElementSetAttributeValue(element, kAXFocusedAttribute as CFString, kCFBooleanTrue) == .success
    }

    public func frame(_ id: String) -> Box? { elements[id].flatMap(frameOf) }
}
