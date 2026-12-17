import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { useEffect } from "react";
import { ErrorState, GithubIcon as Github } from "@/components/bits";
import { Shell } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { useApi } from "@/lib/hooks";
import { Link } from "@/lib/router";

/** GitHub sends the browser here after the App is created from the manifest; next stop is its install page. */
export function GitHubCreatedPage() {
	const api = useApi();
	const qc = useQueryClient();
	const q = new URLSearchParams(window.location.search);
	const code = q.get("code") ?? "";
	const state = q.get("state") ?? "";
	// A query, not an effect: the code is single-use and a query runs once per key.
	const convert = useQuery({
		queryKey: ["github-convert", code],
		queryFn: () => api.convertGitHub(code, state),
		enabled: !!code,
		retry: false,
		staleTime: Number.POSITIVE_INFINITY,
	});

	useEffect(() => {
		if (!convert.data) return;
		qc.invalidateQueries({ queryKey: ["github-status"] });
		api.installGitHub(convert.data.install_url);
	}, [convert.data, api, qc]);

	return (
		<Shell>
			<div className="mx-auto flex max-w-[560px] flex-col gap-4 px-[max(16px,3vw)] pb-[72px] pt-16">
				<section className="flex flex-col items-start gap-3 rounded-[14px] bg-white p-6 card-ring">
					<Github aria-hidden="true" className="size-6" />
					{!code ? (
						<ErrorState className="w-full" error={new Error("GitHub did not send a code. Start again from New project.")} />
					) : convert.isError ? (
						<ErrorState className="w-full" error={convert.error} />
					) : (
						<p className="inline-flex items-center gap-2 text-base" aria-live="polite">
							<Loader2 aria-hidden="true" className="size-4 animate-spin" />
							{convert.data ? "Opening GitHub to install the app…" : "Creating your GitHub App…"}
						</p>
					)}
					{(!code || convert.isError) && (
						<Button asChild variant="outline">
							<Link to="/projects/new">Back to New project</Link>
						</Button>
					)}
				</section>
			</div>
		</Shell>
	);
}
