import { chunkLines } from "./hooks";

test("chunkLines keeps a cut line for the next poll and counts bytes", () => {
	const a = chunkLines({ text: "Step 1 ✓\nStep 2 hal", next: 999, done: false }, 0);
	expect(a.lines).toEqual(["Step 1 ✓"]);
	expect(a.next).toBe(new TextEncoder().encode("Step 1 ✓\n").length);
	const b = chunkLines({ text: "Step 2 half\nlast", next: 40, done: true }, a.next);
	expect(b).toEqual({ lines: ["Step 2 half", "last"], next: 40, done: true });
	expect(chunkLines({ text: "", next: 5, done: false }, 5)).toEqual({ lines: [], next: 5, done: false });
});
