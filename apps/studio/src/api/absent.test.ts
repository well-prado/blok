import { describe, expect, it } from "vitest";
import { isAway } from "./absent";
import { ApiError } from "./client";
import { isOff } from "./observe";

const refused = (status: number, errorType: string) => new ApiError(status, "x", "x", { errorType });

describe("an app that is not there", () => {
	it("is not one that keeps nothing", () => {
		expect(isAway(refused(503, "app_away"))).toBe(true);
		expect(isOff(refused(503, "app_did_not_answer"))).toBe(false);
		expect(isOff(refused(404, "no_backend"))).toBe(true);
		expect(isOff(refused(503, "not_open"))).toBe(true);
	});
});
