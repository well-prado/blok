// A five-field crontab with an IANA timezone, read the way blokctl's own scheduler reads it
// (crates/blok-domain/src/cron.rs): names (jan, sun), 7 = Sunday, @daily and friends, and day
// of month OR day of week when both are restricted. The clock uses it to wake a Hibernate app
// just before one of its crons fires. Wall-clock times a DST jump skips never fire.

export interface Schedule {
  minute: Set<number>;
  hour: Set<number>;
  day: Set<number>;
  month: Set<number>;
  /** 0 is Sunday. */
  weekday: Set<number>;
  anyDay: boolean;
  anyWeekday: boolean;
}

const MACROS: Record<string, string> = {
  "@yearly": "0 0 1 1 *",
  "@annually": "0 0 1 1 *",
  "@monthly": "0 0 1 * *",
  "@weekly": "0 0 * * 0",
  "@daily": "0 0 * * *",
  "@midnight": "0 0 * * *",
  "@hourly": "0 * * * *",
};
const MONTHS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const MINUTE = 60_000;

/** Parses a schedule; throws on anything blokctl would refuse. */
export function parseSchedule(text: string): Schedule {
  const trimmed = text.trim();
  const fields = (MACROS[trimmed.toLowerCase()] ?? trimmed).split(/\s+/);
  if (fields.length !== 5) throw new Error(`"${text}" is not a five-field schedule`);
  const weekday = field(fields[4], 0, 7, WEEKDAYS, 0);
  if (weekday.delete(7)) weekday.add(0);
  return {
    minute: field(fields[0], 0, 59),
    hour: field(fields[1], 0, 23),
    day: field(fields[2], 1, 31),
    month: field(fields[3], 1, 12, MONTHS, 1),
    weekday,
    anyDay: fields[2].startsWith("*"),
    anyWeekday: fields[4].startsWith("*"),
  };
}

function field(text: string, min: number, max: number, names?: string[], offset = 0): Set<number> {
  const out = new Set<number>();
  for (const part of text.split(",")) {
    const [range, step, extra] = part.split("/");
    if (!range || extra !== undefined || (step !== undefined && !/^[1-9]\d*$/.test(step))) {
      throw new Error(`"${part}" is not a valid cron field`);
    }
    let start = min;
    let end = max;
    if (range !== "*") {
      const [from, to, more] = range.split("-");
      if (more !== undefined || to === "") throw new Error(`"${part}" is not a valid cron field`);
      start = atom(from, min, max, names, offset);
      end = to !== undefined ? atom(to, min, max, names, offset) : step !== undefined ? max : start;
      if (end < start) throw new Error(`"${part}" runs backwards`);
    }
    for (let v = start; v <= end; v += Number(step ?? 1)) out.add(v);
  }
  return out;
}

function atom(raw: string, min: number, max: number, names: string[] | undefined, offset: number): number {
  const named = names?.indexOf(raw.toLowerCase()) ?? -1;
  const value = named >= 0 ? named + offset : /^\d+$/.test(raw) ? Number(raw) : NaN;
  if (!(value >= min && value <= max)) throw new Error(`"${raw}" is outside ${min}-${max}`);
  return value;
}

const formats = new Map<string, Intl.DateTimeFormat>();

/** The wall clock of an instant in a timezone. */
export function wallClock(ms: number, tz: string) {
  let f = formats.get(tz);
  if (!f) {
    f = new Intl.DateTimeFormat("en-US", {
      timeZone: tz,
      hourCycle: "h23",
      month: "numeric",
      day: "numeric",
      weekday: "short",
      hour: "numeric",
      minute: "numeric",
    });
    formats.set(tz, f);
  }
  const parts = Object.fromEntries(f.formatToParts(ms).map((p) => [p.type, p.value]));
  return {
    month: Number(parts.month),
    day: Number(parts.day),
    weekday: WEEKDAYS.indexOf(String(parts.weekday).toLowerCase()),
    hour: Number(parts.hour),
    minute: Number(parts.minute),
  };
}

function dateMatches(s: Schedule, w: ReturnType<typeof wallClock>): boolean {
  const day = s.day.has(w.day);
  const weekday = s.weekday.has(w.weekday);
  return s.month.has(w.month) && (s.anyDay || s.anyWeekday ? day && weekday : day || weekday);
}

/**
 * The fire times in (fromMs, toMs], oldest first. Steps a minute at a time inside a matching
 * hour, and to the next local :00 outside one.
 */
export function fireTimes(s: Schedule, tz: string, fromMs: number, toMs: number): number[] {
  const out: number[] = [];
  let at = Math.floor(fromMs / MINUTE) * MINUTE + MINUTE;
  while (at <= toMs) {
    const w = wallClock(at, tz);
    if (!dateMatches(s, w) || !s.hour.has(w.hour)) {
      at += (60 - w.minute) * MINUTE;
      continue;
    }
    if (s.minute.has(w.minute)) out.push(at);
    at += MINUTE;
  }
  return out;
}

/** The next fire time after `fromMs` within `horizonMs`, or null. */
export function nextFire(s: Schedule, tz: string, fromMs: number, horizonMs = 86_400_000): number | null {
  // One day at a time, so a daily cron does not walk a whole horizon of minutes.
  for (let from = fromMs; from < fromMs + horizonMs; from += 86_400_000) {
    const hit = fireTimes(s, tz, from, Math.min(from + 86_400_000, fromMs + horizonMs))[0];
    if (hit !== undefined) return hit;
  }
  return null;
}
