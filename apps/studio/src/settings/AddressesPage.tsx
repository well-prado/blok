import { Empty, Mark, Mono, Panel, Skeleton, Status, Table } from "@/ds";
import { duration } from "@/lib/format";
import { Trouble } from "@/shell/Page";
import { Places } from "./Places";
import { useEdge } from "./api";
import { addressesOf } from "./words";

const DAY = 86_400_000;
const COLUMNS = [
	{ name: "Endereço", width: "minmax(200px, 1.4fr)" },
	{ name: "Vai para", width: "minmax(180px, 1.2fr)" },
	{ name: "Certificado", width: "minmax(150px, 1fr)" },
	{ name: "Vence", width: "110px", align: "right" as const },
];

/** The hosts of the edge that `blokctl serve` puts in front of the app. */
export function AddressesPage() {
	const edge = useEdge();
	const rows = edge.data ? addressesOf(edge.data) : [];
	return (
		<Places at="/settings/addresses">
			{edge.isError && !edge.data ? (
				<Trouble error={edge.error} retry={edge.refetch} />
			) : edge.isPending ? (
				<Skeleton width="100%" height={220} radius={20} />
			) : rows.length ? (
				<>
					{edge.data?.lastError && (
						<p role="alert" className="err">
							<Mark color="red" />
							{edge.data.lastError.message}
						</p>
					)}
					<Panel>
						<Table
							label="Endereços"
							columns={COLUMNS}
							minWidth={680}
							rows={rows.map((row) => ({
								key: row.host,
								cells: [
									<Status key="host" look={row.trouble ? "fail" : "ok"}>
										{row.host}
									</Status>,
									<Mono key="to">{row.target}</Mono>,
									<span key="cert" style={{ color: row.trouble ? "var(--rtxt)" : "var(--t2)" }}>
										{row.trouble ?? row.certificate}
									</span>,
									<Mono key="ends" color={row.soon ? "atxt" : "t3"}>
										{row.daysLeft == null ? "" : row.daysLeft <= 0 ? "venceu" : duration(row.daysLeft * DAY)}
									</Mono>,
								],
							}))}
						/>
					</Panel>
				</>
			) : (
				<div className="page-mid">
					<Empty shape="hb" title={edge.data?.enabled ? "Nenhum endereço" : "Sem endereço neste computador"} />
				</div>
			)}
		</Places>
	);
}
