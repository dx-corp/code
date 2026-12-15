import CoreGraphics
import Foundation
import Testing
@testable import DesktopPerception

@Test func displayMapRoundTripsOnARetinaSecondaryDisplay() {
    let map = DisplayMap(displayID: 2, screen: Box(x: -1440, y: 0, width: 1440, height: 900), imageWidth: 1440, imageHeight: 900)
    #expect(map.toScreen(CGRect(x: 100, y: 50, width: 200, height: 20)) == Box(x: -1340, y: 50, width: 200, height: 20))
    let half = DisplayMap(displayID: 1, screen: Box(x: 0, y: 0, width: 1512, height: 982), imageWidth: 1440, imageHeight: 935)
    let back = half.toImage(half.toScreen(CGRect(x: 720, y: 400, width: 100, height: 40)).rect)
    #expect(abs(back.minX - 720) < 2 && abs(back.minY - 400) < 2)
    #expect(half.toImage(CGRect(x: 5000, y: 0, width: 10, height: 10)).isEmpty)
}

@Test func aStillScreenAndACaretBlinkEmitNothing() {
    var gate = ChangeGate(minArea: 900, interval: 0.25)
    let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
    #expect(gate.take(at: 0, bounds: bounds).isEmpty)
    gate.add([CGRect(x: 300, y: 200, width: 2, height: 18)])
    #expect(gate.take(at: 1, bounds: bounds).isEmpty)
    #expect(gate.take(at: 2, bounds: bounds).isEmpty)
}

@Test func changesMergeUntilTheIntervalThenEmitOnePaddedRegion() {
    var gate = ChangeGate(minArea: 900, interval: 0.25, padding: 8)
    let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
    gate.add([CGRect(x: 100, y: 100, width: 40, height: 40)])
    #expect(gate.take(at: 1.0, bounds: bounds) == [CGRect(x: 92, y: 92, width: 56, height: 56)])
    gate.add([CGRect(x: 0, y: 0, width: 40, height: 40)])
    #expect(gate.take(at: 1.1, bounds: bounds).isEmpty)  // within the interval: held, not lost
    gate.add([CGRect(x: 60, y: 60, width: 40, height: 40)])
    #expect(gate.take(at: 1.3, bounds: bounds) == [CGRect(x: 0, y: 0, width: 108, height: 108)])
}

@Test func scatteredChangesStaySeparateAndOutsideTheFocusAreIgnored() {
    var gate = ChangeGate(minArea: 100, interval: 0, padding: 0, maxRegions: 2)
    let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
    gate.add([CGRect(x: 0, y: 0, width: 32, height: 32), CGRect(x: 1400, y: 860, width: 32, height: 32)])
    #expect(gate.take(at: 1, bounds: bounds).count == 2)
    gate.add([CGRect(x: 0, y: 0, width: 32, height: 32), CGRect(x: 100, y: 0, width: 32, height: 32), CGRect(x: 1400, y: 860, width: 32, height: 32)])
    #expect(gate.take(at: 2, bounds: bounds) == [CGRect(x: 0, y: 0, width: 132, height: 32), CGRect(x: 1400, y: 860, width: 32, height: 32)])
    gate.focus = CGRect(x: 0, y: 0, width: 700, height: 900)
    gate.add([CGRect(x: 1000, y: 100, width: 200, height: 200)])
    #expect(gate.take(at: 3, bounds: bounds).isEmpty)
}

@Test func tileHashesFindOnlyTheTilesThatChanged() {
    let width = 128, height = 64, stride = width * 4
    var pixels = [UInt8](repeating: 0, count: stride * height)
    let before = pixels.withUnsafeBytes { TileHashes(bytes: $0, width: width, height: height, bytesPerRow: stride) }
    for y in 40..<44 { for x in 70..<80 { pixels[y * stride + x * 4] = 255 } }
    let after = pixels.withUnsafeBytes { TileHashes(bytes: $0, width: width, height: height, bytesPerRow: stride) }
    #expect(after.changed(since: before) == [CGRect(x: 64, y: 32, width: 32, height: 32)])
    #expect(after.changed(since: after).isEmpty)
}

@Test func linesSplitAcrossReadsAreJoined() {
    var buffer = LineBuffer()
    #expect(buffer.push(Data("{\"id\":1".utf8)).isEmpty)
    let lines = buffer.push(Data(",\"op\":\"stop\"}\n{\"id\":2}\n".utf8))
    #expect(lines.map { String(decoding: $0, as: UTF8.self) } == ["{\"id\":1,\"op\":\"stop\"}", "{\"id\":2}"])
}

@Test func wireRepliesAreSingleJSONLines() throws {
    let data = Wire.reply(7, Wire.object(Box(x: 1, y: 2, width: 3, height: 4)))
    #expect(data.last == 0x0A && data.dropLast().contains(0x0A) == false)
    let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
    #expect((object?["result"] as? [String: Any])?["width"] as? Int == 3)
    #expect(Wire.box(["x": 1, "y": 2, "width": 0, "height": 4]) == nil)
}

@Test func aSpinnerThatKeepsChangingInPlaceIsMutedUntilTheNextKeyframe() {
    var gate = ChangeGate(minArea: 100, interval: 0, padding: 0, muteAfter: 3)
    let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
    let spinner = CGRect(x: 30, y: 270, width: 32, height: 32)
    for tick in 1...3 {
        gate.add([spinner])
        #expect(gate.take(at: Double(tick) * 0.2, bounds: bounds) == [spinner])
    }
    gate.add([spinner])
    #expect(gate.take(at: 0.8, bounds: bounds).isEmpty)
    gate.add([spinner, CGRect(x: 600, y: 400, width: 64, height: 64)])
    #expect(gate.take(at: 1.0, bounds: bounds) == [CGRect(x: 600, y: 400, width: 64, height: 64)])
    gate.reset()
    gate.add([spinner])
    #expect(gate.take(at: 1.2, bounds: bounds) == [spinner])
}

@Test func aFieldThatChangesEverySecondIsNeverMuted() {
    var gate = ChangeGate(minArea: 100, interval: 0.15, padding: 0, muteAfter: 3)
    let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
    let field = CGRect(x: 300, y: 300, width: 200, height: 40)
    for second in 1...6 {
        gate.add([field])
        #expect(gate.take(at: Double(second), bounds: bounds) == [field])
    }
}
