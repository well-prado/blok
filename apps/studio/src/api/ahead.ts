import type { QueryClient } from "@tanstack/react-query";
import { queries } from "./hooks";

/**
 * What the screen at `path` shows, asked for together with who is in and not after it, once a ticket let
 * the page in: each question is a trip to a service that may be far away.
 */
export function readAhead(cache: QueryClient, path: string) {
	cache.prefetchQuery(queries.workflows());
	if (path.startsWith("/w/")) cache.prefetchQuery(queries.workflow(decodeURIComponent(path.slice(3))));
	else if (path === "/" || path === "/map") cache.prefetchQuery(queries.map());
}
