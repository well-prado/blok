/**
 * Thin (~45 LOC) framework adapters for Hono, Fastify, and Express over the Rust `blok-napi` kernel.
 * Zero business logic duplicated in JS — validation, auth, HMAC, retry, WASI, and durability run in Rust.
 */
export interface NativeBlokKernel {
  answerHttp(workflowId: string, requestJson: string, rawBody?: Buffer): Promise<string>;
}

export interface HttpAnswer {
  status: number;
  body: unknown;
}

async function runAnswer(
  kernel: NativeBlokKernel,
  workflowId: string,
  req: { method: string; body: unknown; query: Record<string, unknown>; params: Record<string, string>; headers: Record<string, string> },
  rawBody?: Buffer,
): Promise<HttpAnswer> {
  const raw = await kernel.answerHttp(workflowId, JSON.stringify(req), rawBody);
  return JSON.parse(raw) as HttpAnswer;
}

/** Hono route handler adapter: `app.post("/orders/:id", honoAdapter(kernel, "workflows/order@1"))`. */
export function honoAdapter(kernel: NativeBlokKernel, workflowId: string) {
  return async (c: { req: { method: string; raw: Request; param: () => Record<string, string>; query: () => Record<string, string> }; json: (body: unknown, status: number) => Response }) => {
    const rawBuf = Buffer.from(await c.req.raw.arrayBuffer());
    const headers: Record<string, string> = {};
    c.req.raw.headers.forEach((v, k) => { headers[k.toLowerCase()] = v; });
    const body = rawBuf.length > 0 ? JSON.parse(rawBuf.toString("utf8")) : {};
    const ans = await runAnswer(kernel, workflowId, {
      method: c.req.method,
      body,
      query: c.req.query(),
      params: c.req.param(),
      headers,
    }, rawBuf);
    return c.json(ans.body, ans.status);
  };
}

/** Fastify / Express compatible route handler adapter. */
export function expressFastifyAdapter(kernel: NativeBlokKernel, workflowId: string) {
  return async (
    req: { method: string; body?: unknown; query?: Record<string, unknown>; params?: Record<string, string>; headers: Record<string, string | string[] | undefined>; rawBody?: Buffer },
    reply: { status: (code: number) => { send?: (b: unknown) => unknown; json?: (b: unknown) => unknown } },
  ) => {
    const headers: Record<string, string> = {};
    for (const [k, v] of Object.entries(req.headers)) {
      if (typeof v === "string") headers[k.toLowerCase()] = v;
      else if (Array.isArray(v) && v[0]) headers[k.toLowerCase()] = v[0];
    }
    const ans = await runAnswer(kernel, workflowId, {
      method: req.method,
      body: req.body ?? {},
      query: req.query ?? {},
      params: req.params ?? {},
      headers,
    }, req.rawBody);
    const res = reply.status(ans.status);
    return res.json ? res.json(ans.body) : res.send?.(ans.body);
  };
}
