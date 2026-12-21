import Collections
import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let sql = ctx["sql"] as! (Any, [Any]) throws -> Any
    let res = try sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"] as? String ?? ""]) as! [String: Any]
    let row = (res["rows"] as! [[String: Any]])[0]
    // A SwiftPM package (ADR 0042), resolved in the build stage from locks/swift/.
    var queue = Deque<Int>([2, 3])
    queue.prepend(1)
    let lang = Array(queue) == [1, 2, 3] ? row["lang"] as? String ?? "" : "swift-collections broke"
    return ["lang": lang, "db": row["db"] as? String ?? ""]
}
