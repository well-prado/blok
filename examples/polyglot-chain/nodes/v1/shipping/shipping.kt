fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {
    val amount = (input["amountCents"] as Number).toLong()
    val cents = if (amount >= 15_000) 0L else 1_500L
    return mapOf("cents" to cents, "totalCents" to amount + cents)
}
