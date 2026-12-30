import AppKit
import Testing
@testable import DesktopPerception

@Test func monitoringNeedsBothPointerAndKeyboard() {
    let monitor = TakeoverMonitor { _ in }
    var requested: [NSEvent.EventTypeMask] = []
    let ready = monitor.start { mask, _ in
        requested.append(mask)
        return NSObject()
    }
    #expect(ready)
    #expect(requested.contains { $0.contains(.mouseMoved) })
    #expect(requested.contains { $0.contains(.keyDown) })
    let missingKeyboard = TakeoverMonitor { _ in }
    let partial = missingKeyboard.start { mask, _ in
        mask.contains(.keyDown) ? nil : NSObject()
    }
    #expect(!partial)
}
