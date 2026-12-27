# What a step of n8n with Python code needs: the items of the step before it, under the names both
# of n8n's Pythons gave them, and its own items with the place each came from.
# Written by `blokctl import n8n`; it is yours to change.
import asyncio
import inspect


class StepError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


class Fields(dict):
    """An object whose fields are read as `item["json"]` or as `item.json`."""

    def __getattr__(self, name):
        try:
            return self[name]
        except KeyError:
            raise AttributeError(name) from None

    def __setattr__(self, name, value):
        self[name] = value

    def to_py(self):
        return self


class Many(list):
    """A list, as n8n's first Python gave it."""

    def to_py(self):
        return self


def _seen(value):
    if isinstance(value, dict):
        return Fields((name, _seen(one)) for name, one in value.items())
    if isinstance(value, list):
        return Many(_seen(one) for one in value)
    return value


def _plain(value):
    """What JSON can hold: a date is a text, and numpy's numbers and arrays are Python's."""
    if isinstance(value, dict):
        return {str(name): _plain(one) for name, one in value.items()}
    if isinstance(value, (list, tuple, set, frozenset)):
        return [_plain(one) for one in value]
    if isinstance(value, bool) or value is None or isinstance(value, (str, int)):
        return value
    if isinstance(value, float):
        return value if value == value and abs(value) != float("inf") else None
    for name in ("isoformat", "tolist"):
        if hasattr(value, name):
            return _plain(getattr(value, name)())
    return str(value)


def _flat(lists):
    return [item for one in lists or [] for item in one or []]


def _ordered(item):
    """The fields in the order the step before gave them: a run keeps its data sorted by name."""
    fields = item.get("json") or {}
    return {name: fields.get(name) for name in item["order"]} if item.get("order") else fields


def _open(item):
    opened = {"json": _ordered(item)}
    if item.get("binary"):
        opened["binary"] = item["binary"]
    return _seen(opened)


class Input:
    """`_input`, or another step's items."""

    def __init__(self, name, lists, own, at):
        self._name, self._at, self._own = name, at, own
        self._lists = None if lists is None else [_flat(one) for one in lists]

    def _read(self):
        if self._lists is None:
            raise StepError("expression_failed", f'The step "{self._name}" did not run before this one.')
        return [item for one in self._lists for item in one]

    def all(self):
        return Many(_open(item) for item in self._read())

    def first(self):
        return next(iter(self.all()), None)

    def last(self):
        return next(reversed(self.all()), None)

    @property
    def item(self):
        items = self._read()
        if self._own is None:
            return _open(items[self._at]) if items else None
        place = (self._own[self._at].get("from") or {}).get(self._name) if self._own else None
        if isinstance(place, list):
            return _open(self._lists[place[0]][place[1]])
        if place is not None:
            return _open(self._lists[0][place])
        if len(items) == 1 or len(items) == len(self._own):
            return _open(items[min(self._at, len(items) - 1)])
        raise StepError("expression_failed", f'Item {self._at} does not say which item of "{self._name}" it came from.')

    @property
    def json(self):
        return self.item.json

    @property
    def binary(self):
        return self.item.binary


class _Nodes(dict):
    def __init__(self, named):
        super().__init__()
        self._named = named

    def __missing__(self, name):
        return self._named(name)


def _names(options, given, items, at):
    nodes = given.get("nodes") or {}

    def named(name):
        return Input(name, nodes.get(name), items, at)

    own = Input(options["name"], [[items]], None, at)
    item = _open(items[at]) if items else Fields(json=Fields())
    return {
        "_": named,
        "_node": _Nodes(named),
        "_input": own,
        "_items": own.all(),
        "_item": item,
        "_json": item.json,
        "_itemIndex": at,
    }


def _work(step, names):
    wanted = inspect.signature(step).parameters
    made = step(**{name: value for name, value in names.items() if name in wanted})
    return asyncio.run(made) if inspect.isawaitable(made) else made


def _item(made):
    if not isinstance(made, dict):
        raise StepError("code_failed", "The code must give a dictionary for each item.")
    return made if isinstance(made.get("json"), dict) else {"json": made}


def _stamp(name, output, made):
    stamped = []
    for at, one in enumerate(made):
        fields = _plain(one["json"])
        item = {"json": fields, "from": {**(one.get("from") or {}), name: [output, at] if output else at}}
        if one.get("binary"):
            item["binary"] = _plain(one["binary"])
        if list(fields) != sorted(fields):
            item["order"] = list(fields)
        stamped.append(item)
    return stamped


def _all(options, given, items, step):
    made = _work(step, _names(options, given, items, 0))
    if not isinstance(made, (dict, list, tuple)):
        raise StepError("code_failed", "The code must give a list of items.")
    made = [_item(one) for one in (made if isinstance(made, (list, tuple)) else [made])]
    out = []
    for at, one in enumerate(made):
        pair = one.get("pairedItem")
        pair = pair.get("item") if isinstance(pair, dict) else pair
        if pair is None:
            pair = at if len(made) == len(items) else 0 if len(items) == 1 else None
        parent = items[pair] if isinstance(pair, int) and 0 <= pair < len(items) else {}
        out.append({**one, "from": parent.get("from")})
    return out


def _known(error):
    return error if getattr(error, "code", None) in ("expression_failed", "code_failed") else StepError("code_failed", str(error) or type(error).__name__)


def _refused(options, item, error):
    fields = _ordered(item) if "error" in options.get("outputs", []) else {}
    return {"json": {**fields, "error": str(error)}, "from": item.get("from")}


def _each(options, given, items, step, failed):
    out = []
    for at, item in enumerate(items):
        try:
            made = _work(step, _names(options, given, items, at))
            if made is not None:
                out.append({**_item(made), "from": item.get("from")})
        except Exception as error:
            if not options.get("onError"):
                raise
            place = failed if "error" in options.get("outputs", []) else out
            place.append(_refused(options, item, _known(error)))
    return out


def code(options, each, step, given):
    """Runs a step's code on its items, once for all of them or once for each."""
    outputs = options.get("outputs", ["items"])
    items = _flat(given.get("items"))
    if not items:
        return {name: [] for name in outputs}
    if options.get("pending"):
        raise StepError("not_translated", f'"{options["name"]}" is not ready: {options["pending"]}')
    if options.get("once"):
        items = items[:1]
    failed = []
    try:
        made = _each(options, given, items, step, failed) if each else _all(options, given, items, step)
    except Exception as error:
        if not options.get("onError"):
            raise _known(error) from error
        made = []
        failed = [_refused(options, items[0], _known(error))]
    by_name = {name: [] for name in outputs}
    by_name[outputs[0]] = made
    by_name["error" if "error" in outputs else outputs[0]].extend(failed)
    if options.get("always") and not any(by_name.values()):
        by_name[outputs[0]] = [{"json": {}, "from": items[0].get("from")}]
    return {name: _stamp(options["name"], at, by_name[name]) for at, name in enumerate(outputs)}
