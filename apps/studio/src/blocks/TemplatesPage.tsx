import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useDeferredValue, useState } from "react";
import { useCan } from "@/api/hooks";
import { type Shelf, planQueries } from "@/api/plans";
import { iconOf } from "@/canvas/graph";
import { shapeOf } from "@/canvas/silhouette";
import { Empty, Mark, Mono, Search, Silhouette, Skeleton, Tile } from "@/ds";
import { LANG, t } from "@/lib/lang";
import { PlanDialog } from "@/plans/PlanDialog";
import { Header, Page, Trouble } from "@/shell/Page";
import { NoCatalog, ShelfTabs } from "./BlocksPage";
import { connectorName, flat } from "./words";

type Recipe = Shelf["recipes"][number];

export const titleOf = (recipe: Recipe) => (LANG === "pt" ? recipe.titles?.["pt-BR"] : undefined) ?? recipe.title ?? connectorName(recipe.name);
/** The workflows a card draws: the longest say the most. */
export const drawnOf = (recipe: Recipe) =>
	(recipe.workflows ?? [])
		.map((workflow) => ({ name: workflow.name, shape: shapeOf(workflow, undefined) }))
		.sort((a, b) => b.shape.length - a.shape.length)
		.slice(0, 2);

const usesOf = (recipe: Recipe) => [...recipe.connectors, ...recipe.blocks];

/** The recipes in which every word is found. */
export function findRecipes(recipes: Recipe[], words: string): Recipe[] {
	const wanted = flat(words).split(/\s+/).filter(Boolean);
	return recipes.filter((recipe) => {
		const text = flat([recipe.name, titleOf(recipe), recipe.description, ...(recipe.keywords ?? []), ...usesOf(recipe).map(connectorName)].join(" "));
		return wanted.every((word) => text.includes(word));
	});
}

export function TemplatesPage({ words }: { words: string }) {
	const go = useNavigate();
	const can = useCan();
	const shelf = useQuery(planQueries.shelf());
	const [picked, setPicked] = useState<Recipe>();
	const found = findRecipes(shelf.data?.recipes ?? [], useDeferredValue(words));
	return (
		<Page label={t("Modelos")}>
			<Header title={t("Blocos")} />
			<div className="page-body scr">
				<div className="bar">
					<ShelfTabs at="templates" q={words} />
					<span style={{ flex: 1 }} />
					<Search value={words} onChange={(q) => go({ to: "/blocks/templates", search: { q: q || undefined }, replace: true })} placeholder={t("Buscar modelo")} />
				</div>
				{shelf.isError && !shelf.data ? (
					shelf.error.message && (shelf.error as { code?: string }).code === "read_only" ? <NoCatalog off retry={shelf.refetch} /> : <Trouble error={shelf.error} retry={shelf.refetch} />
				) : shelf.isPending || shelf.data.catalog === "loading" ? (
					<div className="models" aria-busy="true">
						{[130, 100, 150, 120, 90, 140, 110, 125].map((width) => (
							<div key={width} className="gp model">
								<Skeleton width={72} height={32} radius={9} />
								<Skeleton width={width} height={14} />
							</div>
						))}
					</div>
				) : shelf.data.catalog !== "ready" && !shelf.data.recipes.length ? (
					<NoCatalog off={shelf.data.catalog === "off"} retry={shelf.refetch} />
				) : found.length ? (
					<div className="models">
						{found.map((recipe) => (
							<button key={recipe.name} type="button" className="gp model hit" title={recipe.description} disabled={!can.build || !!recipe.has} onClick={() => setPicked(recipe)}>
								{drawnOf(recipe).length ? (
									<span className="model-shapes">
										{drawnOf(recipe).map(({ name, shape }) => (
											<Silhouette key={name} shape={shape} state="off" label={name} scale={0.7} />
										))}
									</span>
								) : (
									<span className="model-uses">
										{(usesOf(recipe).length ? usesOf(recipe) : ["db/"]).slice(0, 4).map((use) => (
											<Tile key={use} icon={iconOf(`${use.replace("@blok/", "")}/`)} />
										))}
									</span>
								)}
								<span className="model-name">
									{titleOf(recipe)}
									<Mono color="t3">{recipe.has ? t("no app") : usesOf(recipe).map(connectorName).join(", ") || t("só o banco")}</Mono>
								</span>
								{recipe.has && <Mark color="green" />}
							</button>
						))}
					</div>
				) : (
					<div className="page-mid">
						<Empty title={t("Nada com “{words}”", { words })} />
					</div>
				)}
			</div>
			{picked && (
				<PlanDialog
					title={titleOf(picked)}
					ask={{ do: "addRecipe", name: picked.name }}
					onClose={() => setPicked(undefined)}
					onDone={({ files }) => {
						const first = files.find((file) => file.change === "added" && /^workflows\/v\d+\/(.+)\/[^/]+\.json$/.test(file.file) && !file.file.endsWith(".test.json"));
						const at = first && /^workflows\/v(\d+)\/(.+)\/[^/]+\.json$/.exec(first.file);
						// The app loads the new workflow a moment later.
						if (at) setTimeout(() => go({ to: "/w/$", params: { _splat: `workflows/${at[2]}@${at[1]}` } }), 1_200);
					}}
				/>
			)}
		</Page>
	);
}
