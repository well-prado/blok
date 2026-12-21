import org.apache.commons.lang3.StringUtils

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    @Suppress("UNCHECKED_CAST")
    val sql = ctx["sql"] as java.util.function.BiFunction<Any?, Any?, Any?>
    @Suppress("UNCHECKED_CAST")
    val res = sql.apply("SELECT CAST(\$1 AS TEXT) AS lang, version() AS db", listOf(input["lang"])) as Map<String, Any?>
    @Suppress("UNCHECKED_CAST")
    val row = (res["rows"] as List<Map<String, Any?>>)[0]
    // commons-lang3 comes from locks/jvm/jars.lock (ADR 0042).
    return mapOf("lang" to StringUtils.lowerCase(row["lang"] as String), "db" to row["db"])
}
