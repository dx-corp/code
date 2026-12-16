import CoreGraphics
import Testing
@testable import DesktopPerception

private func target(
    pid: Int32 = 42, window: Int? = 10, title: String = "Order draft",
    x: Int = -200, focused: Int? = 3
) -> ActionTarget<Int> {
    ActionTarget(pid: pid, window: window, title: title,
                 frame: Box(x: x, y: 100, width: 180, height: 50), focused: focused)
}

@Test func aLookalikeWindowCannotReceiveThePreviousRequest() {
    let observed = target()
    let at = CGPoint(x: -150, y: 125)
    for kind in ["activate", "press", "set_value", "focus", "type", "key", "click", "scroll"] {
        let point = ["click", "scroll"].contains(kind) ? at : nil
        #expect(observed.permits(kind, current: target(), point: point))
        for other in [target(pid: 56), target(window: 11), target(window: nil), target(title: "Another draft")] {
            #expect(!observed.permits(kind, current: other, point: point))
        }
    }
}

@Test func replacementReadbackMatchesTheOriginalWindowFieldAndFullText() {
    func confirmed(_ value: Any?, _ expected: String, in current: ActionTarget<Int> = target(focused: 4),
                   field: Int = 4) -> Bool {
        let edit = FieldReplacement(target: target(), id: "w.1", field: 4, text: expected)
        return edit.matches(in: current, field: field, value: value)
    }
    let prefix = String(repeating: "x", count: 180)
    #expect(confirmed("A9", "A9"))
    #expect(confirmed("", ""))
    #expect(confirmed(prefix + "z", prefix + "z"))
    #expect(!confirmed(prefix + "z", prefix + "b"))
    #expect(!confirmed(" A9 ", "A9"))
    #expect(!confirmed(nil, ""))
    #expect(!confirmed(42, "42"))
    #expect(!confirmed("A9", "A9", field: 5))
    #expect(!confirmed("A9", "A9", in: target(window: 11)))
    #expect(!confirmed("A9", "A9", in: target(pid: 12)))
}

@Test func keyboardInputRequiresTheSameField() {
    for kind in ["type", "key"] {
        #expect(!target().permits(kind, current: target(focused: 4), point: nil))
        #expect(!target().permits(kind, current: target(focused: nil), point: nil))
    }
    let noField = target(focused: nil)
    #expect(!noField.permits("type", current: noField, point: nil))
    let missing = target(window: nil)
    #expect(!missing.permits("set_value", current: missing, point: nil))
}

@Test func aCachedPointCannotFollowAWindowToAnotherPosition() {
    let at = CGPoint(x: -150, y: 125)
    for kind in ["click", "scroll"] {
        #expect(!target().permits(kind, current: target(x: -190), point: at))
        #expect(!target().permits(kind, current: target(), point: nil))
        #expect(!target().permits(kind, current: target(), point: CGPoint(x: -20, y: 145)))
        #expect(!target().permits(kind, current: target(), point: CGPoint(x: -150, y: 99)))
    }
    // AX input still names the same element after a move.
    #expect(target().permits("set_value", current: target(x: -190), point: nil))
}
