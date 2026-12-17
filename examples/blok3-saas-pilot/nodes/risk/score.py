# Python 3 persistent worker node (`risk/score@1`)
import sys


class RiskError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code


def execute(input, _ctx):
    amount = int(input.get("amountCents", 0))
    subject = str(input.get("subject", ""))
    score = 15 + min(75, amount // 2000)
    if "blocked" in subject.lower() or score > 80:
        raise RiskError("high_risk", f"Checkout blocked by fraud policy (score={score}).")
    return {
        "score": score,
        "decision": "approve",
        "runtime": f"python-{sys.version_info.major}.{sys.version_info.minor}",
    }
