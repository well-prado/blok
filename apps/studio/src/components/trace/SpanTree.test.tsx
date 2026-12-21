import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { SpanTreeView, TraceTreeView } from "./SpanTree";

const row = (id: string, path?: string, within?: string) => ({ span: { id, ms: 2, ok: true, path, within } });

describe("SpanTreeView", () => {
	it("draws a subtree per call that opens and closes", () => {
		render(
			<SpanTreeView
				rows={[
					row("workflows/checkout@1"),
					row("workflows/charge@1", "pay1"),
					row("ledger/reserve@1", "pay1:reserve", "pay1"),
					row("workflows/charge@1", "pay2"),
					row("ledger/reserve@1", "pay2:reserve", "pay2"),
				]}
			/>,
		);
		expect(screen.getAllByText("reserve")).toHaveLength(2);
		fireEvent.click(screen.getByRole("button", { name: "Close pay1" }));
		expect(screen.getAllByText("reserve")).toHaveLength(1);
		fireEvent.click(screen.getByRole("button", { name: "Open pay1" }));
		expect(screen.getAllByText("reserve")).toHaveLength(2);
	});

	it("says so when the run has no spans", () => {
		render(<SpanTreeView rows={[]} />);
		expect(screen.getByText("No spans recorded for this run.")).toBeTruthy();
	});
});

describe("TraceTreeView", () => {
	it("draws an outside service's span between the two BLOK runs it joins", () => {
		const base = { external: false, startMs: 0, durationMs: 2, ok: true } as const;
		render(
			<TraceTreeView
				trace={{
					traceId: "t",
					spans: [
						{ ...base, spanId: "a", name: "workflows/a@1", kind: "run", runId: "ra" },
						{ ...base, spanId: "b", parentSpanId: "o", name: "workflows/b@1", kind: "run", runId: "rb" },
						{ ...base, spanId: "o", parentSpanId: "a", name: "POST /hop", kind: "external", external: true, service: "inventory" },
					],
				}}
			/>,
		);
		expect(screen.getByText("inventory")).toBeTruthy();
		fireEvent.click(screen.getByRole("button", { name: "Close POST /hop" }));
		expect(screen.queryByText("workflows/b@1")).toBeNull();
		fireEvent.click(screen.getByRole("button", { name: "Close workflows/a@1" }));
		expect(screen.queryByText("POST /hop")).toBeNull();
	});
});
