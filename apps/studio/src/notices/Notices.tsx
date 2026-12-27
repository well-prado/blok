import { Link } from "@tanstack/react-router";
import { Button, Mark, Mono, type Place, Popover, Skeleton, cx } from "@/ds";
import { ago } from "@/lib/format";
import { t } from "@/lib/lang";
import { type Notice, useNotices, useRead } from "./api";
import { say } from "./words";
import "./notices.css";

export function Notices({ at, onClose }: { at: Place; onClose: () => void }) {
	const list = useNotices();
	const read = useRead();
	const all = list.data?.notices ?? [];
	const blind = list.isError || !!list.data?.failed.length;
	return (
		<Popover label={t("Avisos|notices")} role="dialog" at={at} width={Math.min(360, innerWidth - 84)} onClose={onClose}>
			<div className="nt-top">
				<h2>{t("Avisos|notices")}</h2>
				{!!list.data?.unread && (
					<Button compact disabled={read.isPending} onClick={() => read.mutate(undefined)}>
						{t("Marcar lidos")}
					</Button>
				)}
			</div>
			{list.isPending ? (
				[180, 220, 150].map((width) => (
					<div key={width} className="it nt" aria-hidden="true">
						<Skeleton width={width} />
					</div>
				))
			) : (
				<>
					{all.map((notice) => (
						<Row
							key={notice.id}
							notice={notice}
							onOpen={() => {
								if (!notice.read) read.mutate([notice.id]);
								onClose();
							}}
						/>
					))}
					{blind && (
						<div className="it nt" role="status">
							<Mark color="amber" />
							<span style={{ flex: 1 }}>{t("Nem tudo pôde ser visto")}</span>
							<Button compact variant="secondary" onClick={() => list.refetch()}>
								{t("Tentar de novo")}
							</Button>
						</div>
					)}
					{!all.length && !blind && <p className="nt-none">{t("Tudo em dia")}</p>}
				</>
			)}
		</Popover>
	);
}

function Row({ notice, onOpen }: { notice: Notice; onOpen: () => void }) {
	const { text, color, link } = say(notice);
	const inside = (
		<>
			<Mark color={notice.read ? "port" : color} />
			<span style={{ flex: 1, minWidth: 0 }} title={notice.to.message}>
				{text}
			</span>
			{notice.atMs && <Mono color="t3">{ago(notice.atMs)}</Mono>}
		</>
	);
	const look = cx("it nt", notice.read && "read");
	return link ? (
		<Link {...link} className={look} onClick={onOpen}>
			{inside}
		</Link>
	) : (
		<div className={look}>{inside}</div>
	);
}
