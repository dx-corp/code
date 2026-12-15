import Foundation

/// The host speaks to the helper in JSON lines: requests on stdin carry an
/// `id` and an `op`; replies echo the id; events carry an `event` name.
public enum Wire {
    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.keyEncodingStrategy = .convertToSnakeCase
        return e
    }()

    public static func line(_ object: [String: Any]) -> Data {
        var data = (try? JSONSerialization.data(withJSONObject: object, options: [.withoutEscapingSlashes])) ?? Data("{}".utf8)
        data.append(0x0A)
        return data
    }

    /// An Encodable value as a JSON object for embedding in a line.
    public static func object<T: Encodable>(_ value: T) -> Any {
        guard let data = try? encoder.encode(value),
              let object = try? JSONSerialization.jsonObject(with: data)
        else { return NSNull() }
        return object
    }

    public static func reply(_ id: Any, _ result: Any) -> Data {
        line(["id": id, "ok": true, "result": result])
    }

    public static func failure(_ id: Any, _ message: String) -> Data {
        line(["id": id, "ok": false, "error": message])
    }

    public static func event(_ name: String, _ fields: [String: Any] = [:]) -> Data {
        var object = fields
        object["event"] = name
        return line(object)
    }

    public static func box(_ value: Any?) -> Box? {
        guard let o = value as? [String: Any],
              let x = (o["x"] as? NSNumber)?.intValue, let y = (o["y"] as? NSNumber)?.intValue,
              let w = (o["width"] as? NSNumber)?.intValue, let h = (o["height"] as? NSNumber)?.intValue,
              w > 0, h > 0
        else { return nil }
        return Box(x: x, y: y, width: w, height: h)
    }
}

/// Splits a byte stream into lines; partial lines wait for more input.
public struct LineBuffer {
    private var pending = Data()
    public init() {}
    public mutating func push(_ data: Data) -> [Data] {
        pending.append(data)
        var lines: [Data] = []
        while let newline = pending.firstIndex(of: 0x0A) {
            lines.append(pending[pending.startIndex..<newline])
            pending = Data(pending[(newline + 1)...])
        }
        if pending.count > 1 << 20 { pending = Data() }  // a runaway line is dropped, not buffered forever
        return lines
    }
}
