/** What comes before BLOK's own addresses: nothing in an app, `/<project>` in the Studio of many projects. */
export function placeOf(pathname: string): string {
	const at = pathname.indexOf("/__blok/");
	return at > 0 ? pathname.slice(0, at) : "";
}

export const HERE = placeOf(location.pathname);
/** Where the screens are. */
export const HOME = `${HERE}/__blok/studio`;
