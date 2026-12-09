type Req = { method: string };
type Res = { end: () => void };
type Router = {
	use: (h: (req: Req, res: Res, next: () => void) => void) => void;
	get: (p: string, h: (req: Req, res: Res) => void) => void;
	post: (p: string, h: (req: Req, res: Res) => void) => void;
};
declare function authorize(req: Req): boolean;

export function registrar(router: Router, caminho: string) {
	router.use((req, res, next) => {
		if (!authorize(req)) return res.end();
		next();
	});
	router.get("/runs", (_req, res) => res.end());
	router.post(caminho, (_req, res) => res.end());
}
