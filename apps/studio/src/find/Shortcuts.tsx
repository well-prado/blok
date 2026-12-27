import { Dialog, Keys } from "@/ds";

export const MOD = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";

/** Every key that does something. A screen that gains one adds it here. */
const SHORTCUTS: { does: string; keys: string[] }[] = [
	{ does: "Buscar", keys: [MOD, "K"] },
	{ does: "Atalhos", keys: ["?"] },
	{ does: "Andar na linha do tempo", keys: ["←", "→"] },
	{ does: "Começo e fim", keys: ["Home", "End"] },
	{ does: "Abrir bloco", keys: ["↵"] },
	{ does: "Fechar", keys: ["esc"] },
];

export function Shortcuts({ onClose }: { onClose: () => void }) {
	return (
		<Dialog title="Atalhos" width={600} onClose={onClose}>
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
