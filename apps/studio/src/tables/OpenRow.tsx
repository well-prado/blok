import { useQuery } from "@tanstack/react-query";
import { Button, Mono, Skeleton } from "@/ds";
import { t } from "@/lib/lang";
import { useCopy } from "@/shell/copy";
import { ToRows, Kept } from "./Value";
import { type Line, type TableInfo, tableQueries } from "./api";
import { asJson, cellOf, cellText, keyOf, stamp } from "./words";

const LONG = 60;

function whole(text: string, json: boolean): string {
	if (!json || text.length < LONG) return text;
	try {
		return JSON.stringify(JSON.parse(text), null, 2);
	} catch {
		return text;
	}
}

/** A row with every value whole, where it stands, and the rows of other tables tied to it. */
export function OpenRow({ table, line, shown }: { table: TableInfo; line: Line; shown: string[] }) {
	const key = keyOf(line, shown, table.columns);
	const read = useQuery(tableQueries.line(table.name, key));
	const copy = useCopy();
	const open = read.data ?? line;
	const columns = read.data?.columns ?? shown;
	const now = Date.now();
	return (
		<div className="tb-open">
			<div className="gp">
				{read.isError ? (
					<p role="alert" className="err">
						{read.error.message === "The row is not there any more." ? t("Esta linha não existe mais") : t("Não deu para ler esta linha")}
					</p>
				) : (
					<dl>
						{table.columns.map((column) => {
							const kept = column.hidden || open.hidden.includes(column.name);
							const text = kept ? null : cellOf(open, columns, column.name);
							const said = text == null ? undefined : (open.names[column.name] ?? stamp(column, text, now));
							const long = !!text && (text.length > LONG || text.includes("\n"));
							return (
								<div key={column.name} className={long ? "wide" : undefined}>
									<dt>{column.name}</dt>
									<dd className="sel scr">
										{kept ? (
											<Kept />
										) : text == null ? (
											<Mono color="t3">{t("vazio")}</Mono>
										) : (
											<Mono color="t1">
												{column.kind === "bool" ? cellText(column, text, now) : whole(text, column.kind === "json")}
												{open.cut.includes(column.name) && "…"}
											</Mono>
										)}
										{said && <span style={{ color: "var(--t3)" }}>{said}</span>}
									</dd>
								</div>
							);
						})}
					</dl>
				)}
				<div className="tb-links">
					{read.isLoading && <Skeleton width={96} height={32} radius={9} />}
					{read.data?.links.map((link) => (
						<ToRows key={`${link.table} ${link.column}`} table={link.table} column={link.column} value={link.value} className="b so">
							{link.table}
							{link.count != null && (
								<Mono color="t3">
									{link.count}
									{link.more && "+"}
								</Mono>
							)}
						</ToRows>
					))}
					<span style={{ flex: 1 }} />
					<Button icon="copy" disabled={read.isLoading || read.isError} onClick={() => copy(asJson(open, columns, table.columns), t("Linha copiada"))}>
						{t("Copiar")}
					</Button>
				</div>
			</div>
		</div>
	);
}
