fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    @Suppress("UNCHECKED_CAST")
    val sql = ctx["sql"] as java.util.function.BiFunction<Any?, Any?, Any?>
    @Suppress("UNCHECKED_CAST")
    val res = sql.apply("SELECT CAST(\$1 AS TEXT) AS lang, version() AS db", listOf(input["lang"])) as Map<String, Any?>
    @Suppress("UNCHECKED_CAST")
    val row = (res["rows"] as List<Map<String, Any?>>)[0]
    return mapOf("lang" to row["lang"], "db" to row["db"])
}
