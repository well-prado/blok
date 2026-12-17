import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderApp } from "./render";

test("the first visit creates the account, then shows the projects", async () => {
	renderApp("/", { signedIn: false, signupOpen: true });
	expect(await screen.findByRole("heading", { name: "Create your account" })).toBeInTheDocument();
	await userEvent.type(screen.getByLabelText("Email"), "me@example.com");
	await userEvent.type(screen.getByLabelText("Password"), "a-long-passphrase");
	await userEvent.click(screen.getByRole("button", { name: "Create account" }));
	expect(await screen.findByRole("heading", { name: "Projects" })).toBeInTheDocument();
	expect(await screen.findByText("gateway")).toBeInTheDocument();
	expect(localStorage.getItem("blokcloud.refresh")).toBe("rt_mock");
});

test("with signup closed it signs in, and a wrong password says so", async () => {
	renderApp("/", { signedIn: false, signupOpen: false });
	expect(await screen.findByRole("heading", { name: "Sign in" })).toBeInTheDocument();
	await userEvent.type(screen.getByLabelText("Email"), "me@example.com");
	await userEvent.type(screen.getByLabelText("Password"), "short");
	await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
	expect(await screen.findByRole("alert")).toHaveTextContent("Invalid email or password.");
	await userEvent.type(screen.getByLabelText("Password"), "-but-longer");
	await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
	expect(await screen.findByRole("heading", { name: "Projects" })).toBeInTheDocument();
});

test("signing out goes back to sign-in", async () => {
	renderApp("/");
	await userEvent.click(await screen.findByRole("button", { name: "Sign out" }));
	expect(await screen.findByRole("heading", { name: /Sign in|Create your account/ })).toBeInTheDocument();
	expect(localStorage.getItem("blokcloud.refresh")).toBeNull();
});
