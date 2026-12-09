import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, posix } from 'node:path';
import { Node, SyntaxKind, type CallExpression, type ObjectLiteralExpression } from 'ts-morph';
import { alcancar, juntar, type ContextoAlcance } from '../sinais.js';
import type { Alcance, Aviso, NoBlok, Rota, WorkflowBlok } from '../types.js';
import { casaPublica } from './comum.js';
import { juntarCaminho } from './hono-express.js';

const METODOS = ['get', 'post', 'put', 'patch', 'delete'];
/** Os gatilhos do Blok, pelo nome que a DSL usa (`http.get(…)`, `cron(…)`). */
const GATILHOS = ['http', 'cron', 'webhook', 'queue', 'pubsub', 'sse', 'websocket', 'ws', 'worker', 'mcp', 'grpc'];
const vazio = (): Alcance => ({ sinais: [], tabelas: [], grava: false });

export interface OpcoesBlok {
  /** Arquivos com rotas registradas num router recebido por parâmetro (`router.get("/x", h)`), e o prefixo onde é montado. */
  roteadores?: Array<{ arquivo: string; variavel: string; prefixo: string }>;
  /** Pastas com workflows em JSON (`{ trigger, steps }`). */
  workflowsJson?: string[];
  /** Nós que conferem quem chama: um workflow que usa um deles tem guarda. */
  nosGuarda?: string[];
}

const literal = (n: Node | undefined): string | undefined =>
  n && (Node.isStringLiteral(n) || Node.isNoSubstitutionTemplateLiteral(n)) ? n.getLiteralText() : undefined;

function propriedade(o: ObjectLiteralExpression, nome: string): Node | undefined {
  const p = o.getProperty(nome);
  return p && Node.isPropertyAssignment(p) ? p.getInitializer() : undefined;
}

/** `http.get("/x")` → { tipo: http, metodo: GET, caminho: /x }; `cron("* * * * *")` → { tipo: cron, alvo }. */
function lerGatilho(n: Node | undefined): WorkflowBlok['gatilho'] | undefined {
  if (!n) return undefined;
  const chamadas = Node.isCallExpression(n) ? [n, ...n.getDescendantsOfKind(SyntaxKind.CallExpression)] : n.getDescendantsOfKind(SyntaxKind.CallExpression);
  for (const c of chamadas) {
    const e = c.getExpression();
    const base = Node.isPropertyAccessExpression(e) ? e.getExpression().getText() : e.getText();
    const metodo = Node.isPropertyAccessExpression(e) ? e.getName() : undefined;
    if (!GATILHOS.includes(base)) continue;
    const alvo = literal(c.getArguments()[0]);
    if (base === 'http' && metodo && METODOS.includes(metodo)) return { tipo: 'http', metodo: metodo.toUpperCase(), caminho: alvo };
    return { tipo: base, alvo: alvo ?? metodo };
  }
  if (Node.isObjectLiteralExpression(n)) {
    for (const t of GATILHOS) {
      const v = propriedade(n, t);
      if (v && Node.isObjectLiteralExpression(v)) {
        return { tipo: t, metodo: literal(propriedade(v, 'method'))?.toUpperCase(), caminho: literal(propriedade(v, 'path')) };
      }
    }
  }
  return undefined;
}

/** O nome do nó de um passo: `step("id", apiCall)` (o import), `step("id", node("@blokjs/x"))` ou `{ node: "x" }`. */
function noDoPasso(ctx: ContextoAlcance, file: string, call: CallExpression): string | undefined {
  const a = call.getArguments()[1];
  if (!a) return undefined;
  if (Node.isCallExpression(a) && a.getExpression().getText() === 'node') return literal(a.getArguments()[0]);
  if (Node.isIdentifier(a)) {
    const sf = ctx.p.arquivos.get(file);
    for (const imp of sf?.getImportDeclarations() ?? []) {
      const nomes = [imp.getDefaultImport()?.getText(), ...imp.getNamedImports().map(i => (i.getAliasNode() ?? i.getNameNode()).getText())];
      if (nomes.includes(a.getText())) return `${imp.getModuleSpecifierValue()}${imp.getDefaultImport()?.getText() === a.getText() ? '' : `#${a.getText()}`}`;
    }
    return a.getText();
  }
  return undefined;
}

function workflowsTs(ctx: ContextoAlcance): WorkflowBlok[] {
  const out: WorkflowBlok[] = [];
  for (const [file, sf] of ctx.p.arquivos) {
    for (const call of sf.getDescendantsOfKind(SyntaxKind.CallExpression)) {
      if (call.getExpression().getText() !== 'workflow') continue;
      const args = call.getArguments();
      const objeto = args.find(Node.isObjectLiteralExpression);
      const nome = literal(args[0]) ?? (objeto ? literal(propriedade(objeto, 'name')) : undefined);
      if (!nome) continue;
      const gatilho = lerGatilho(objeto ? propriedade(objeto, 'trigger') : undefined) ?? { tipo: 'nenhum' };
      const passos: string[] = [];
      for (const s of call.getDescendantsOfKind(SyntaxKind.CallExpression)) {
        if (s.getExpression().getText() !== 'step') continue;
        const n = noDoPasso(ctx, file, s);
        if (n) passos.push(n);
      }
      // Forma de objeto: steps: [{ node: "x" }]
      for (const o of call.getDescendantsOfKind(SyntaxKind.ObjectLiteralExpression)) {
        const n = literal(propriedade(o, 'node')) ?? literal(propriedade(o, 'use'));
        if (n) passos.push(n);
      }
      out.push({ id: `workflow ${nome}`, nome, formato: 'ts', gatilho, passos, ref: { file, line: call.getStartLineNumber() } });
    }
  }
  return out;
}

function arquivosJson(raiz: string, pasta: string): string[] {
  const out: string[] = [];
  const andar = (rel: string) => {
    let nomes: string[];
    try { nomes = readdirSync(join(raiz, rel)); } catch { return; } // pasta citada no config que sumiu: o checar acusa
    for (const n of nomes) {
      if (n === 'node_modules' || n.startsWith('.')) continue;
      const r = posix.join(rel, n);
      if (statSync(join(raiz, r)).isDirectory()) andar(r);
      else if (n.endsWith('.json')) out.push(r);
    }
  };
  andar(pasta);
  return out;
}

function workflowsJson(raiz: string, pastas: string[], avisos: Aviso[]): WorkflowBlok[] {
  const out: WorkflowBlok[] = [];
  for (const pasta of pastas) {
    for (const file of arquivosJson(raiz, pasta)) {
      let d: Record<string, unknown>;
      try { d = JSON.parse(readFileSync(join(raiz, file), 'utf8')); } catch { avisos.push({ texto: `${file} não é JSON válido`, ref: { file, line: 1 } }); continue; }
      if (!d || typeof d !== 'object' || !d.trigger || !Array.isArray(d.steps)) continue;
      const t = d.trigger as Record<string, Record<string, unknown> | undefined>;
      const tipo = Object.keys(t)[0] ?? 'nenhum';
      const g = t[tipo] ?? {};
      const gatilho = tipo === 'http'
        ? { tipo, metodo: String(g.method ?? 'GET').toUpperCase(), caminho: typeof g.path === 'string' ? g.path : undefined }
        : { tipo, alvo: typeof g.schedule === 'string' ? g.schedule : typeof g.expression === 'string' ? g.expression : undefined };
      const passos = (d.steps as Array<Record<string, unknown>>).map(s => String(s.use ?? s.node ?? '')).filter(Boolean);
      const nome = typeof d.name === 'string' ? d.name : file;
      out.push({ id: `workflow ${nome}`, nome, formato: 'json', gatilho, passos, ref: { file, line: 1 } });
    }
  }
  return out;
}

/** `defineNode({ name: "x", execute })`: o nome, onde mora e o que o corpo alcança. */
function nos(ctx: ContextoAlcance): NoBlok[] {
  const out: NoBlok[] = [];
  for (const [file, sf] of ctx.p.arquivos) {
    for (const call of sf.getDescendantsOfKind(SyntaxKind.CallExpression)) {
      if (call.getExpression().getText() !== 'defineNode') continue;
      const o = call.getArguments().find(Node.isObjectLiteralExpression);
      const nome = (o && literal(propriedade(o, 'name'))) ?? /nodes\/[^/]+\/([^/@]+)/.exec(file)?.[1] ?? file;
      out.push({ id: `no ${nome} ${file}`, nome, ref: { file, line: call.getStartLineNumber() }, ...alcancar(ctx, o ? [o] : []) });
    }
  }
  return out;
}

/** Rotas de um router recebido por parâmetro (o TraceRouter do Studio), com os `router.use(…)` do arquivo herdados. */
function rotasDeRoteador(ctx: ContextoAlcance, r: { arquivo: string; variavel: string; prefixo: string }, avisos: Aviso[]): Rota[] {
  const sf = ctx.p.arquivos.get(r.arquivo);
  if (!sf) { avisos.push({ texto: `brain.config.ts cita o router ${r.arquivo}, que o brain não leu` }); return []; }
  const middlewares: Alcance[] = [];
  const achadas: Array<{ metodo: string; caminho: string; line: number; alcance: Alcance }> = [];
  for (const call of sf.getDescendantsOfKind(SyntaxKind.CallExpression)) {
    const e = call.getExpression();
    if (!Node.isPropertyAccessExpression(e) || e.getExpression().getText() !== r.variavel) continue;
    const metodo = e.getName();
    if (metodo === 'use') { middlewares.push(alcancar(ctx, call.getArguments())); continue; }
    if (!METODOS.includes(metodo)) continue;
    const caminho = literal(call.getArguments()[0]);
    if (caminho === undefined) { avisos.push({ texto: `${r.variavel}.${metodo}() com caminho calculado ficou de fora`, ref: { file: r.arquivo, line: call.getStartLineNumber() } }); continue; }
    achadas.push({ metodo: metodo.toUpperCase(), caminho, line: call.getStartLineNumber(), alcance: alcancar(ctx, call.getArguments().slice(1)) });
  }
  return achadas.map(a => {
    const caminho = juntarCaminho(r.prefixo, a.caminho);
    return {
      id: `${a.metodo} ${caminho}`, metodo: a.metodo, caminho, origem: 'blok-trace' as const,
      ref: { file: r.arquivo, line: a.line }, publica: casaPublica(caminho, ctx.p.config.publicas),
      ...juntar(a.alcance, middlewares),
    };
  });
}

/**
 * O Blok: os workflows (TS e JSON) com o gatilho e os nós de cada passo, as rotas HTTP que eles declaram, as rotas do
 * router do Studio (`/__blok/*`) e os nós (`defineNode`). Workflow sem nome literal, gatilho calculado e passo com nó
 * calculado ficam de fora ou sem nó; nada disso some em silêncio: aparece nos avisos quando o brain não consegue ler.
 */
export function coletarBlok(ctx: ContextoAlcance, op: OpcoesBlok): { rotas: Rota[]; workflows: WorkflowBlok[]; nos: NoBlok[]; avisos: Aviso[] } {
  const avisos: Aviso[] = [];
  const workflows = [...workflowsTs(ctx), ...workflowsJson(ctx.p.raiz, op.workflowsJson ?? [], avisos)]
    .sort((a, b) => a.nome.localeCompare(b.nome));
  const guarda = new Set(op.nosGuarda ?? []);
  const rotas: Rota[] = [];
  const ids = new Set<string>();
  for (const w of workflows) {
    if (w.gatilho.tipo !== 'http') continue;
    if (!w.gatilho.caminho) { avisos.push({ texto: `${w.id}: gatilho HTTP com caminho calculado`, ref: w.ref }); continue; }
    const metodo = w.gatilho.metodo ?? 'GET';
    let id = `${metodo} ${w.gatilho.caminho}`;
    if (ids.has(id)) id = `${id} (${w.nome})`;
    ids.add(id);
    const guardas = w.passos.filter(n => guarda.has(n));
    rotas.push({
      id, metodo, caminho: w.gatilho.caminho, origem: 'blok-workflow', ref: w.ref,
      publica: casaPublica(w.gatilho.caminho, ctx.p.config.publicas),
      ...vazio(), sinais: guardas.map(n => ({ id: 'no-guarda', tipo: 'guarda' as const, funcao: n })),
    });
  }
  for (const r of op.roteadores ?? []) rotas.push(...rotasDeRoteador(ctx, r, avisos));
  return { rotas, workflows, nos: nos(ctx), avisos };
}
