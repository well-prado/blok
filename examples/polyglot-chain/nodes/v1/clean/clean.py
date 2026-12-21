def execute(input, ctx):
    def tidy(text):
        return " ".join(text.split())

    lines = [{**line, "name": tidy(line["name"])} for line in input["lines"]]
    return {"customer": tidy(input["customer"]).title(), "lines": lines}
