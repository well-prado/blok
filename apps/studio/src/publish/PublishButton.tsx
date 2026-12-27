import { useState } from "react";
import { Button, Icon, Mono, cx } from "@/ds";
import { PublishDialog } from "./PublishDialog";
import { useWaiting } from "./api";

/** At the foot of the sidebar, while something waits. */
export function PublishRow({ small }: { small: boolean }) {
	const waiting = useWaiting();
	const [open, setOpen] = useState(false);
	const total = waiting?.files.length ?? 0;
	return (
		<>
			{waiting && (
				<div style={{ padding: small ? "0 8px 8px" : "0 10px 8px" }}>
					<button type="button" className={cx("sn", "sn-publish")} aria-label={`Publicar, ${total} ${total === 1 ? "mudança" : "mudanças"}`} title={small ? "Publicar" : undefined} onClick={() => setOpen(true)}>
						<Icon name="upload" />
						{!small && (
							<>
								<span className="nm">{waiting.pull ? `Pull request ${waiting.pull.number}` : "Publicar"}</span>
								<Mono color="t3" size={12}>
									{total}
								</Mono>
							</>
						)}
					</button>
				</div>
			)}
			{open && <PublishDialog onClose={() => setOpen(false)} />}
		</>
	);
}

/** In the place of "Salvo", when there is nothing left to save and something to publish. */
export function PublishButton({ otherwise }: { otherwise: React.ReactNode }) {
	const waiting = useWaiting();
	const [open, setOpen] = useState(false);
	return (
		<>
			{waiting ? (
				<Button variant="primary" onClick={() => setOpen(true)}>
					Publicar
				</Button>
			) : (
				otherwise
			)}
			{open && <PublishDialog onClose={() => setOpen(false)} />}
		</>
	);
}
