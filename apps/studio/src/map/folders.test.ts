import { describe, expect, it } from "vitest";
import type { WorkflowInfo } from "@/api/types";
import { allOf, folderAt, tree } from "@/lib/names";
import { crumbs } from "./MapPage";

const of = (...ids: string[]) => tree(ids.map((id) => ({ id }) as WorkflowInfo));

describe("the map by folders", () => {
	it("opens the folder that is asked for, and nothing for one that is not there", () => {
		const root = of("workflows/shop/orders/pay@1", "workflows/shop/orders/create@1", "workflows/users/create@1");
		expect(folderAt(root, "shop/orders")?.workflows.map((one) => one.id)).toEqual(["workflows/shop/orders/create@1", "workflows/shop/orders/pay@1"]);
		expect(folderAt(root, "shop/none")).toBeNull();
		expect(folderAt(root)).toBe(root);
	});

	it("starts inside a single folder that holds everything", () => {
		const root = of("workflows/v1/orders/pay@1", "workflows/v1/users/create@1");
		expect(folderAt(root)?.folders.map((one) => one.path)).toEqual(["v1/orders", "v1/users"]);
	});

	it("counts what is inside the folders of a folder", () => {
		const root = of("workflows/shop/pay@1", "workflows/shop/stock/add@1");
		expect(allOf(root).length).toBe(2);
	});

	it("leads back through each folder around it", () => {
		expect(crumbs("shop/stock/in")).toEqual([
			{ text: "Mapa", link: { to: "/map", search: {} } },
			{ text: "Shop", link: { to: "/map", search: { folder: "shop" } } },
			{ text: "Stock", link: { to: "/map", search: { folder: "shop/stock" } } },
		]);
	});
});
