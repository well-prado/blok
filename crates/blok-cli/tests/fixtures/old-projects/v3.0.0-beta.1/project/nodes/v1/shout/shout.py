# Node implementation for demo/shout@1 (Python 3 persistent worker).
# Business errors: raise an exception with a `code` attribute declared in the contract.
def execute(input, ctx):
    return {"ok": True, "echo": input}
