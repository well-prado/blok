import { Dialog, Keys } from "@/ds";
import { t } from "@/lib/lang";

export const MOD = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";

/** Every key that does something. A screen that gains one adds it here. */
const SHORTCUTS: { does: string; keys: string[] }[] = [
	{ does: t("Buscar"), keys: [MOD, "K"] },
	{ does: t("Atalhos"), keys: ["?"] },
	{ does: t("Andar na linha do tempo"), keys: ["←", "→"] },
	{ does: t("Começo e fim"), keys: ["Home", "End"] },
	{ does: t("Abrir bloco"), keys: ["↵"] },
	{ does: t("Fechar"), keys: ["esc"] },
	{ does: t("Novo workflow"), keys: ["N"] },
	{ does: t("Mudar o nome"), keys: ["F2"] },
	{ does: t("Guardar"), keys: [MOD, "S"] },
	{ does: t("Desfazer"), keys: [MOD, "Z"] },
	{ does: t("Copiar bloco"), keys: [MOD, "C"] },
	{ does: t("Colar bloco"), keys: [MOD, "V"] },
	{ does: t("Apagar bloco"), keys: ["Del"] },
];

export function Shortcuts({ onClose }: { onClose: () => void }) {
	return (
		<Dialog title={t("Atalhos")} width={600} onClose={onClose}>
			<div className="keys-list">
				{SHORTCUTS.map(({ does, keys }) => (
					<div key={does}>
						{does}
						<Keys keys={keys} />
					</div>
				))}
			</div>
		</Dialog>
	);
}
