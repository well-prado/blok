import { describe, expect, test } from "bun:test";
import { fireTimes, nextFire, parseSchedule, wallClock } from "../../lib/wiring/cron.ts";

const at = (iso: string) => Date.parse(iso);
const iso = (ms: number[]) => ms.map((m) => new Date(m).toISOString());

describe("parseSchedule", () => {
  test("lists, ranges, steps, names, 7 as Sunday and macros", () => {
    const s = parseSchedule("*/15 9-17 * jan,JUL mon-fri");
    expect([...s.minute]).toEqual([0, 15, 30, 45]);
    expect([...s.hour]).toEqual([9, 10, 11, 12, 13, 14, 15, 16, 17]);
    expect([...s.month]).toEqual([1, 7]);
    expect([...s.weekday]).toEqual([1, 2, 3, 4, 5]);
    expect([...parseSchedule("0 0 * * 7").weekday]).toEqual([0]);
    expect([...parseSchedule("5/20 * * * *").minute]).toEqual([5, 25, 45]);
    expect(parseSchedule("@daily")).toEqual(parseSchedule("0 0 * * *"));
  });

  test("refuses what blokctl refuses", () => {
    for (const bad of ["* * * *", "60 * * * *", "*/0 * * * *", "5-1 * * * *", "* * * foo *", "1-2-3 * * * *", "* * 0 * *"]) {
      expect(() => parseSchedule(bad)).toThrow();
    }
  });
});

describe("fireTimes", () => {
  test("every minute: the minutes in (from, to]", () => {
    const s = parseSchedule("* * * * *");
    expect(iso(fireTimes(s, "UTC", at("2026-12-17T11:30:20Z"), at("2026-12-17T11:31:35Z")))).toEqual(["2026-12-17T11:31:00.000Z"]);
    expect(fireTimes(s, "UTC", at("2026-12-17T11:30:00Z"), at("2026-12-17T11:30:59Z"))).toEqual([]);
  });

  test("a timezone moves the fire time: 03:17 in São Paulo is 06:17 UTC", () => {
    const s = parseSchedule("17 3 * * *");
    const tz = "America/Sao_Paulo";
    expect(iso(fireTimes(s, tz, at("2026-12-17T06:16:00Z"), at("2026-12-17T06:18:00Z")))).toEqual(["2026-12-17T06:17:00.000Z"]);
    expect(fireTimes(s, "UTC", at("2026-12-17T06:16:00Z"), at("2026-12-17T06:18:00Z"))).toEqual([]);
    expect(wallClock(at("2026-12-17T06:17:00Z"), tz)).toEqual({ month: 12, day: 17, weekday: 4, hour: 3, minute: 17 });
  });

  test("DST: a skipped wall-clock time never fires, a repeated one fires twice", () => {
    const s = parseSchedule("30 2 * * *");
    // 2026-03-08 02:00 EST jumps to 03:00 EDT: no 02:30.
    expect(fireTimes(s, "America/New_York", at("2026-03-08T05:00:00Z"), at("2026-03-08T09:00:00Z"))).toEqual([]);
    const back = parseSchedule("30 1 * * *");
    // 2026-11-01 01:00-02:00 happens twice (EDT, then EST).
    expect(iso(fireTimes(back, "America/New_York", at("2026-11-01T04:00:00Z"), at("2026-11-01T07:00:00Z")))).toEqual([
      "2026-11-01T05:30:00.000Z",
      "2026-11-01T06:30:00.000Z",
    ]);
  });

  test("day of month OR day of week when both are restricted, AND when one is *", () => {
    const either = parseSchedule("0 12 1 * mon");
    // 2026-12-01 is a Tuesday (the 1st), 2026-12-07 a Monday.
    const dec = fireTimes(either, "UTC", at("2026-11-30T13:00:00Z"), at("2026-12-08T00:00:00Z"));
    expect(iso(dec)).toEqual(["2026-12-01T12:00:00.000Z", "2026-12-07T12:00:00.000Z"]);
    const mondays = parseSchedule("0 12 * * mon");
    expect(iso(fireTimes(mondays, "UTC", at("2026-11-30T13:00:00Z"), at("2026-12-08T00:00:00Z")))).toEqual(["2026-12-07T12:00:00.000Z"]);
  });
});

describe("nextFire", () => {
  test("the next fire within the horizon, or null", () => {
    expect(nextFire(parseSchedule("0 4 * * *"), "UTC", at("2026-12-17T11:30:00Z"))).toBe(at("2026-12-18T04:00:00Z"));
    expect(nextFire(parseSchedule("0 4 1 1 *"), "UTC", at("2026-12-17T11:30:00Z"))).toBeNull();
    expect(nextFire(parseSchedule("0 4 1 1 *"), "UTC", at("2026-12-17T11:30:00Z"), 40 * 86_400_000)).toBe(at("2027-01-01T04:00:00Z"));
  });
});
