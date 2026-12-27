// `$jmespath(value, query)` for the steps that search with it, on the library of that name.
// Run `npm install` (or `bun install`) once.
import jmespath from "jmespath";
import { searches } from "../lib/items.mjs";

searches.search = (value, query) => jmespath.search(value, query);
