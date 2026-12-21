import Foundation

func execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {
    let sql = ctx["sql"] as! (Any, [Any]) throws -> Any
    let res = try sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"] as? String ?? ""]) as! [String: Any]
    let row = (res["rows"] as! [[String: Any]])[0]
    return ["lang": row["lang"] as? String ?? "", "db": row["db"] as? String ?? ""]
}
