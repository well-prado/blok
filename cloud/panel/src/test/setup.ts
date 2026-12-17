import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";

// jsdom logs "not implemented" for it; navigation calls it on every route change.
window.scrollTo = () => {};

afterEach(() => {
	cleanup();
	localStorage.clear();
	history.replaceState(null, "", "/");
});
