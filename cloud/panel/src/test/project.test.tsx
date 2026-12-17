import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { PendingPatch } from "@/lib/api";
import { createMockApi } from "@/lib/mock";
import { renderApp } from "./render";

// The mock seeds gateway first: id p_1, deploys #1 to #6, #3 failed, #6 current.
const GATEWAY = "/projects/p_1";

test("roll back to an earlier deploy, then undo it", async () => {
	const api = createMockApi({ latency: 0 });
	const rollback = vi.spyOn(api, "rollback");
	renderApp(`${GATEWAY}/deployments`, { api });

	const rows = await screen.findAllByRole("listitem");
	expect(within(rows[0] as HTMLElement).getByText("Current")).toBeInTheDocument();
	expect(screen.getByRole("link", { name: "See why deploy #3 failed" })).toBeInTheDocument();

	await userEvent.click(screen.getByRole("button", { name: "Roll back to deploy #5" }));
	expect(await screen.findByText("Production is now #5. Same image, nothing rebuilt.")).toBeInTheDocument();
	expect(rollback).toHaveBeenLastCalledWith("p_1", 5);

	await userEvent.click(screen.getByRole("button", { name: "Undo" }));
	expect(await screen.findByText("Production is back on #6.")).toBeInTheDocument();
	expect(rollback).toHaveBeenLastCalledWith("p_1", 6);
	// The rollbacks show up as deploys of their own.
	expect(await screen.findByText("Rollback to #6")).toBeInTheDocument();
	expect(screen.getByText("Rollback to #5")).toBeInTheDocument();
});

test("settings wait for the next deploy: stage, discard, stage again and deploy", async () => {
	const api = createMockApi({ latency: 0 });
	const patches: PendingPatch[] = [];
	const patch = api.patchPending;
	api.patchPending = (id, body) => {
		patches.push(body);
		return patch(id, body);
	};
	renderApp(`${GATEWAY}/settings`, { api });

	await userEvent.click(await screen.findByRole("radio", { name: /Hibernate/ }));
	const bar = await screen.findByRole("region", { name: "Staged changes" });
	expect(bar).toHaveTextContent("1 change waiting");
	expect(bar).toHaveTextContent("Plan: Hibernate");
	// Hibernate has no custom domains: the live one stays until the deploy, with a warning.
	expect(screen.getByText(/pay-dev\.example\.com stop answering after the next deploy/)).toBeInTheDocument();

	await userEvent.click(screen.getByRole("button", { name: "Discard" }));
	await waitFor(() => expect(screen.queryByRole("region", { name: "Staged changes" })).not.toBeInTheDocument());
	expect(screen.getByRole("radio", { name: /Always-on/ })).toBeChecked();

	// A secret variable: sealed before it leaves the browser, shown as dots, marked not deployed.
	await userEvent.type(screen.getByLabelText("New variable name"), "PSP_TOKEN");
	await userEvent.click(screen.getByRole("checkbox", { name: "Secret" }));
	await userEvent.type(screen.getByLabelText("New variable value"), "tok-123");
	await userEvent.click(screen.getByRole("button", { name: "Add variable" }));
	expect(await screen.findByRole("region", { name: "Staged changes" })).toHaveTextContent("Variable PSP_TOKEN");
	expect(screen.getByText("Not deployed")).toBeInTheDocument();
	const sent = patches.at(-1)?.env?.[0];
	expect(sent).toMatchObject({ key: "PSP_TOKEN", kind: "secret" });
	expect(sent && "value" in sent ? sent.value : "").toMatch(/^e1\.mock-1\./);

	await userEvent.click(screen.getByRole("button", { name: "Remove BLOK_PUBLIC_CHECKOUT_URL" }));
	expect(await screen.findByText("2 changes waiting")).toBeInTheDocument();
	expect(screen.getByText("Removed on deploy")).toBeInTheDocument();

	await userEvent.click(screen.getByRole("button", { name: "Deploy changes" }));
	await waitFor(() => expect(window.location.pathname).toMatch(/^\/deploys\//));
	const s = await api.settings("p_1");
	expect(s.pending).toBeNull();
	expect(s.env.map((e) => e.key)).toEqual(["PSP_TOKEN"]);
	expect(s.env[0]).toEqual({ key: "PSP_TOKEN", kind: "secret", set: true });
});
