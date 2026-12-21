import blok.BlokError;
import java.util.Map;

final class Tax {
    private static final Map<String, Integer> PERCENT = Map.of("SP", 18, "RJ", 20, "MG", 18, "SC", 17);

    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        Integer percent = PERCENT.get((String) input.get("state"));
        if (percent == null) {
            throw new BlokError("unknown_state", "No tax rate for " + input.get("state") + ".");
        }
        long amount = ((Number) input.get("amountCents")).longValue();
        long cents = amount * percent / 100;
        return Map.of("cents", cents, "totalCents", amount + cents);
    }
}
