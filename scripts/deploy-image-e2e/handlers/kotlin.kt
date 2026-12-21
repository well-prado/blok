import org.apache.commons.lang3.StringUtils

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    @Suppress("UNCHECKED_CAST")
    val sql = ctx["sql"] as java.util.function.BiFunction<Any?, Any?, Any?>
    @Suppress("UNCHECKED_CAST")
    val res = sql.apply("SELECT CAST(\$1 AS TEXT) AS lang, version() AS db", listOf(input["lang"])) as Map<String, Any?>
    @Suppress("UNCHECKED_CAST")
    val row = (res["rows"] as List<Map<String, Any?>>)[0]
    // A third-party package from locks/jvm (ADR 0042).
    return mapOf("lang" to row["lang"], "db" to row["db"], "package" to StringUtils.capitalize("blok"))
}
