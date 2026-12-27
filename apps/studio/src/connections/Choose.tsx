import { useDeferredValue, useState } from "react";
import { Cap, CapGrid, Dialog, Search, Skeleton } from "@/ds";
import { t } from "@/lib/lang";
import { type Connection, type Service, useServices } from "./api";
import { categoryOf, iconOf, serviceName, stateOf } from "./words";

const unready = ["missing", "not_connected"];

/** What to connect: first what the workflows already ask for, then any service of the catalog. */
export function Choose(p: { connections: Connection[]; onOpen: (name: string) => void; onService: (service: Service) => void; onOther: () => void; onClose: () => void }) {
	const [words, setWords] = useState("");
	const { services, reading, catalog } = useServices(useDeferredValue(words));
	const typed = words.trim().toLowerCase();
	const asked = p.connections.filter((one) => unready.includes(one.state) && `${one.name} ${one.provider ?? ""}`.toLowerCase().includes(typed));
	return (
		<Dialog title={t("Conectar")} width={560} onClose={p.onClose}>
			<div className="cn-choose">
				<Search value={words} onChange={setWords} placeholder={t("Buscar serviço")} width="100%" autoFocus />
				<div className="cn-options scr">
					<CapGrid min={220} label={t("Serviços")}>
						{asked.map((one) => (
							<Cap key={one.name} icon={iconOf(one.name, one.provider)} name={one.name} sub={stateOf(one.state).word.toLowerCase()} port="red" trouble onClick={() => p.onOpen(one.name)} />
						))}
						{services.map((service) => (
							<Cap key={service.name} icon={iconOf(service.name, service.provider, service.category)} name={serviceName(service.name)} sub={categoryOf(service)} onClick={() => p.onService(service)} />
						))}
						{reading && !services.length && [1, 2, 3, 4].map((one) => <Skeleton key={one} width="100%" height={64} radius={13} />)}
						{!reading && <Cap icon="plus" name={t("Outro serviço")} sub={catalog || services.length ? t("seus campos") : t("sem o catálogo")} onClick={p.onOther} />}
					</CapGrid>
				</div>
			</div>
		</Dialog>
	);
}
