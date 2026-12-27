import { type ReactNode, createContext, useCallback, useContext, useMemo, useRef, useState } from "react";
import { Toast, type Tone } from "@/ds";

interface Said {
	text: ReactNode;
	color?: Tone;
	action?: ReactNode;
}

const Say = createContext<(said: Said) => void>(() => {});

/** One short line at the foot of the page, gone by itself. */
export const useSay = () => useContext(Say);

export function Toasts({ children }: { children: ReactNode }) {
	const [said, setSaid] = useState<Said | null>(null);
	const due = useRef<ReturnType<typeof setTimeout>>(undefined);
	const say = useCallback((next: Said) => {
		clearTimeout(due.current);
		setSaid(next);
		due.current = setTimeout(() => setSaid(null), next.action ? 8000 : 5000);
	}, []);
	return (
		<Say value={useMemo(() => say, [say])}>
			{children}
			{said && (
				<div className="toast-at">
					<Toast color={said.color} action={said.action}>
						{said.text}
					</Toast>
				</div>
			)}
		</Say>
	);
}
