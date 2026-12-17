import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { NewProject } from "@/lib/api";
import { createMockApi } from "@/lib/mock";
import { renderApp } from "./render";

test("connect GitHub, import HybridPay at gateway/, fill it in and deploy", async () => {
	const api = createMockApi({ latency: 0 });
	const sent: NewProject[] = [];
	const create = api.createProject;
	api.createProject = (body) => {
		sent.push(body);
		return create(body);
	};
	renderApp("/projects/new", { api });

	// Manifest -> /github/created -> convert -> install -> back on /projects/new.
	await userEvent.click(await screen.findByRole("button", { name: "Connect GitHub" }));
	await userEvent.click(await screen.findByRole("button", { name: "Import well-prado/HybridPay" }));
	await waitFor(() => expect(window.location.pathname).toBe("/projects/new"));

	expect(await screen.findByText("gateway/blok.json")).toBeInTheDocument();
	expect(screen.getByText("106 workflows")).toBeInTheDocument();
	expect(screen.getByText("59 HTTP · 26 crons · 46 queues")).toBeInTheDocument();
	expect(screen.getByText(/rarely sleep/)).toBeInTheDocument();
	expect(screen.getByRole("radio", { name: /Always-on/ })).toBeChecked();
	const root = screen.getByLabelText("Root directory");
	expect(within(root).getAllByRole("option").map((o) => o.textContent)).toEqual(["gateway/", "research/core26/repro/"]);
	expect(screen.getAllByRole("group", { name: /^Connection / })).toHaveLength(12);

	// One JSON object fills every connection card it names.
	fireEvent.paste(screen.getAllByLabelText("asaas field name")[0] as HTMLElement, {
		clipboardData: { getData: () => JSON.stringify({ asaas: { apiKey: "k-1", baseUrl: "https://api.example" }, jwt: { secret: "s-1" } }) },
	});
	expect(screen.getAllByLabelText("asaas field name").map((i) => (i as HTMLInputElement).value)).toEqual(["apiKey", "baseUrl"]);
	await userEvent.type(screen.getByLabelText("Value of BLOK_PUBLIC_CHECKOUT_URL"), "https://pay.example/checkout");

	// "gateway" is taken in the mock: the API's 409 shows, a new name deploys.
	await userEvent.click(screen.getByRole("button", { name: "Deploy gateway" }));
	expect(await screen.findByText("A project named gateway exists.")).toBeInTheDocument();
	await userEvent.clear(screen.getByLabelText("Project name"));
	await userEvent.type(screen.getByLabelText("Project name"), "gateway-dev");
	await userEvent.click(screen.getByRole("button", { name: "Deploy gateway-dev" }));

	expect(await screen.findByRole("heading", { name: /Building gateway-dev|Queued: gateway-dev/ })).toBeInTheDocument();
	expect(window.location.pathname).toMatch(/^\/deploys\//);
	const body = sent.at(-1) as NewProject;
	expect(body).toMatchObject({ name: "gateway-dev", repo: "well-prado/HybridPay", root_dir: "gateway/", plan: "always_on", region: "centralus", installation_id: 1 });
	// Connection values leave the browser sealed; a public variable stays plain.
	expect(body.connections.asaas?.apiKey).toMatch(/^e1\.mock-1\./);
	expect(body.connections.jwt?.secret).toMatch(/^e1\.mock-1\./);
	expect(body.env).toEqual([{ key: "BLOK_PUBLIC_CHECKOUT_URL", kind: "public", value: "https://pay.example/checkout" }]);
});

test("a repository without blok.json says so", async () => {
	const api = createMockApi({ latency: 0 });
	renderApp("/projects/new", { api });
	await userEvent.click(await screen.findByRole("button", { name: "Connect GitHub" }));
	await userEvent.click(await screen.findByRole("button", { name: "Import well-prado/marketing-site" }));
	expect(await screen.findByText("No blok.json in this repository.")).toBeInTheDocument();
	expect(screen.getByRole("button", { name: /^Deploy / })).toBeDisabled();
});
