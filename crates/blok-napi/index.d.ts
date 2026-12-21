/* TypeScript definitions for @blokjs/kernel (Rust N-API binding). */

export type JsNodeReply = (ok: boolean, payload: string) => void;
export type JsNodeHandler = (
  inputJson: string,
  ctxJson: string,
  reply: JsNodeReply,
) => void;

export declare class BlokKernelBuilder {
  constructor();

  /** Registers an in-process TypeScript/JavaScript node callback. */
  registerJsNode(contractJson: string, handler: JsNodeHandler): void;

  /** Registers a sandboxed WASI 0.2 Component node inside the host process. */
  registerWasiNode(
    contractJson: string,
    manifestJson: string,
    wasmBytes: Buffer,
  ): void;

  /** Registers a Blok 3 IR workflow JSON document under `id`. */
  registerWorkflow(id: string, workflowJson: string): void;

  /** Attaches an explicit request schema for an HTTP workflow. */
  setBuiltRequest(workflowId: string, schemaJson: string): void;

  /** Sets a runtime environment variable exposed during signature resolution. */
  setEnv(key: string, value: string): void;

  /** Registers an isolated S10 external service connection (never read from process.env). */
  setConnection(name: string, fieldsJson: string): void;

  /** Configures enabled modular pluggable runtimes checked at `build()`. */
  setProjectRuntimes(configJson: string): void;

  /** Enables the in-memory durable run journal for wait/resume/undo testing. */
  enableMemoryJournal(): void;

  /** Compiles and validates the immutable Rust kernel (fail-closed on missing host runtimes). */
  build(): BlokKernel;
}

export declare class BlokKernel {
  /** Executes a registered node or workflow by id and returns JSON-encoded output. */
  call(id: string, inputJson: string, optionsJson?: string | null): Promise<string>;

  /** Resumes a suspended durable workflow run from its saved journal checkpoint. */
  resumeRun(runId: string): Promise<string>;

  /** Evaluates an incoming HTTP request through signature check, auth policy, and workflow execution. */
  answerHttp(
    workflowId: string,
    requestJson: string,
    rawBody?: Buffer | null,
    nowMs?: number | null,
  ): Promise<string>;

  /** Generates a complete OpenAPI 3.1 JSON specification for all HTTP workflows. */
  openapi(title: string, version: string): string;

  /** Probes this machine for all 16 pluggable runtimes and returns a JSON report. */
  discoverHostRuntimes(): string;

  /** Verifies a project's runtime configuration against installed host binaries. */
  checkProjectRuntimes(configJson: string): string;
}

/** Computes the next RFC 3339 UTC timestamp for a cron schedule (five fields, or six with seconds) in an IANA timezone. */
export declare function nextScheduleRun(
  scheduleExpr: string,
  afterIso: string,
  timezone: string,
): string;
