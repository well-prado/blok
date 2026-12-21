import java.util.List;
import java.util.Map;
import java.util.function.BiFunction;
import org.apache.commons.lang3.StringUtils;

public final class __CLASS__ {
    @SuppressWarnings("unchecked")
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        BiFunction<Object, Object, Object> sql = (BiFunction<Object, Object, Object>) ctx.get("sql");
        Map<String, Object> res = (Map<String, Object>) sql.apply("SELECT CAST($1 AS TEXT) AS lang, version() AS db", List.of(input.get("lang")));
        Map<String, Object> row = ((List<Map<String, Object>>) res.get("rows")).get(0);
        // A third-party package from locks/jvm (ADR 0042).
        return Map.of("lang", row.get("lang"), "db", row.get("db"), "package", StringUtils.capitalize("blok"));
    }
}
