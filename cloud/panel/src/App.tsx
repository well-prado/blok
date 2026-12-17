import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import type { Api } from "@/lib/api";
import { withSealedSecrets } from "@/lib/envelope";
import { ApiContext } from "@/lib/hooks";
import { match, usePath } from "@/lib/router";
import { DeployPage } from "@/pages/Deploy";
import { GitHubCreatedPage } from "@/pages/GitHubCreated";
import { NewProjectPage } from "@/pages/NewProject";
import { ProjectPage } from "@/pages/Project";
import { ProjectsPage } from "@/pages/Projects";
import { SignInPage } from "@/pages/SignIn";

export function App({ api, client }: { api: Api; client?: QueryClient }) {
	const [qc] = useState(() => client ?? new QueryClient({ defaultOptions: { queries: { retry: 1, staleTime: 2000 } } }));
	const [authed, setAuthed] = useState<boolean | null>(null);
	// Secrets leave the browser sealed, whichever client is underneath.
	const sealed = useMemo(() => withSealedSecrets(api), [api]);

	useEffect(() => {
		api.onSignedOut(() => {
			qc.clear();
			setAuthed(false);
		});
		api.restore().then(setAuthed, () => setAuthed(false));
	}, [api, qc]);

	return (
		<ApiContext.Provider value={sealed}>
			<QueryClientProvider client={qc}>
				{authed === null ? (
					<div className="mx-auto max-w-sm p-10" aria-busy="true" aria-label="Loading">
						<Skeleton className="h-10 w-full" />
					</div>
				) : authed ? (
					<Routes />
				) : (
					<SignInPage onDone={() => setAuthed(true)} />
				)}
			</QueryClientProvider>
		</ApiContext.Provider>
	);
}

function Routes() {
	const path = usePath();
	let m: Record<string, string> | null;
	// GitHub's setup_url lands on /projects/new (block D).
	if (path === "/projects/new") return <NewProjectPage />;
	if (path === "/github/created") return <GitHubCreatedPage />;
	if ((m = match("/deploys/:id", path))) return <DeployPage id={m.id as string} />;
	if ((m = match("/projects/:id/:tab?", path))) return <ProjectPage id={m.id as string} tab={m.tab ?? "overview"} />;
	return <ProjectsPage />;
}
