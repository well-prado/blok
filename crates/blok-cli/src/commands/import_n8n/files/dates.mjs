// Dates for the steps that read one: `$now`, `$today`, `DateTime` and `.toDateTime()`, on Luxon,
// the library n8n documents for them. Run `npm install` (or `bun install`) once.
import { DateTime as Luxon, Duration, Interval } from "luxon";
import { dates, zones } from "../lib/items.mjs";

// In the workflow's time zone, where the call names none.
const makes = { fromISO: 1, fromMillis: 1, fromSeconds: 1, fromJSDate: 1, fromObject: 1, fromSQL: 1, fromHTTP: 1, fromRFC2822: 1, fromFormat: 2, fromString: 2 };
export const DateTime = new Proxy(Luxon, {
  get: (on, name) => {
    const zone = zones.getStore();
    if (zone && (name === "now" || name === "local")) return (...args) => (args.length ? on.local(...args, { zone }) : on.now().setZone(zone));
    if (!zone || !makes[name]) return on[name];
    return (...args) => {
      const given = args.slice(0, makes[name]);
      return on[name](...given, { zone, ...args[makes[name]] });
    };
  },
});
dates.DateTime = DateTime;
export { Duration, Interval };
