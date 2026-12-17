import { useQuery } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { BlokMark } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { useApi } from "@/lib/hooks";

export function SignInPage({ onDone }: { onDone: () => void }) {
	const api = useApi();
	const open = useQuery({ queryKey: ["signup-open"], queryFn: () => api.signupOpen() });
	const [email, setEmail] = useState("");
	const [password, setPassword] = useState("");
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);
	const signup = open.data === true;

	const submit = async (e: FormEvent) => {
		e.preventDefault();
		setBusy(true);
		setError(null);
		try {
			await (signup ? api.signUp(email, password) : api.signIn(email, password));
			onDone();
		} catch (err) {
			setError((err as Error).message);
		} finally {
			setBusy(false);
		}
	};

	return (
		<div className="flex min-h-screen items-center justify-center bg-[#fafafa] px-4">
			<main className="w-full max-w-[380px]">
				<div className="mb-6 flex items-center gap-2 text-[15px] font-semibold">
					<BlokMark className="h-[22px] w-7" />
					BLOK Cloud
				</div>
				<div className="rounded-[14px] bg-white p-6 card-ring">
					{open.isPending ? (
						<div aria-busy="true" aria-label="Loading" className="flex flex-col gap-3">
							<Skeleton className="h-7 w-2/3" />
							<Skeleton className="h-11 w-full" />
							<Skeleton className="h-11 w-full" />
						</div>
					) : (
						<form onSubmit={submit} className="flex flex-col gap-4" noValidate>
							<div>
								<h1 className="text-2xl font-semibold tracking-[-0.02em]">
									{signup ? "Create your account" : "Sign in"}
								</h1>
								<p className="mt-1 text-[13px] text-muted-foreground">
									{signup
										? "You are the first here: this account owns the panel. Signup closes after it."
										: "Deploy BLOK apps from GitHub."}
								</p>
							</div>
							<div>
								<Label htmlFor="email" className="mb-1.5 text-[13px]">
									Email
								</Label>
								<Input
									id="email"
									type="email"
									autoComplete="email"
									required
									value={email}
									onChange={(e) => setEmail(e.target.value)}
								/>
							</div>
							<div>
								<Label htmlFor="password" className="mb-1.5 text-[13px]">
									Password
								</Label>
								<Input
									id="password"
									type="password"
									autoComplete={signup ? "new-password" : "current-password"}
									minLength={8}
									required
									aria-describedby={signup ? "pw-hint" : undefined}
									value={password}
									onChange={(e) => setPassword(e.target.value)}
								/>
								{signup && (
									<p id="pw-hint" className="mt-1.5 text-[13px] text-muted-foreground">
										At least 8 characters.
									</p>
								)}
							</div>
							{error && (
								<p role="alert" className="text-[13px] text-[#b91c1c]">
									{error}
								</p>
							)}
							<Button type="submit" size="lg" disabled={busy}>
								{busy ? "One moment…" : signup ? "Create account" : "Sign in"}
							</Button>
						</form>
					)}
				</div>
			</main>
		</div>
	);
}
