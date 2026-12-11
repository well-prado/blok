import { existsSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { BrainConfig } from './generator/config.js';

/**
 * O que o brain precisa saber do Blok além do código. O config não descreve o código: só diz onde olhar.
 * Se uma guarda trocar de nome ou uma pasta sumir, o brain avisa e o `checar` falha.
 *
 * O Blok não tem Next.js nem migrações SQL. O coletor próprio (generator/coletores/blok.ts) lê os workflows em TS
 * e em JSON (o gatilho e o nó de cada passo), as rotas HTTP que eles declaram, as rotas do Studio (`/__blok/*`)
 * e os nós (`defineNode`). O coletor genérico lê as rotas Hono escritas direto; e vêm os módulos, os ciclos de
 * import e os `catch {}` vazios.
 * O brain fica em tools/brain, dois níveis abaixo da raiz.
 */
const raiz = resolve(fileURLToPath(new URL('.', import.meta.url)), '../..');
const existe = (p: string) => existsSync(join(raiz, p));

const partes = [
  { nome: 'runner', pastas: ['core/runner/src'] },
  { nome: 'shared', pastas: ['core/shared/src'] },
  { nome: 'core', pastas: ['core/core/src'] },
  { nome: 'workflow-helper', pastas: ['core/workflow-helper/src'] },
  { nome: 'triggers', pastas: ['triggers'] },
  { nome: 'nodes', pastas: ['nodes'] },
  { nome: 'packages', pastas: ['packages'] },
  { nome: 'studio', pastas: ['apps/studio'] },
].filter(p => p.pastas.every(existe));

export const config: BrainConfig = {
  nome: 'Blok',
  raiz,
  partes,
  ignorar: [
    /\.(test|spec)\.[cm]?[jt]sx?$/,
    /\.d\.ts$/,
    /(^|\/)__type-tests__\//,
    /(^|\/)(__tests__|__mocks__|fixtures|tests?|e2e|examples|template|templates|scaffold-templates|tools\/brain)\//,
    /\.stories\.[jt]sx?$/,
    /(^|\/)(routeTree\.gen|.*\.gen)\.ts$/,
    // Extensões de editor e o app desktop: não são o servidor.
    /^packages\/(vscode-extension|intellij-plugin|neovim-plugin)\//,
  ],
  honoExpress: true,
  blok: {
    // O router do Studio: registerTraceRoutes(router) é montado em /__blok pelo gatilho HTTP.
    roteadores: [{ arquivo: 'core/runner/src/tracing/TraceRouter.ts', variavel: 'router', prefixo: '/__blok' }],
    workflowsJson: ['workflows', 'triggers/http/workflows'].filter(existe),
    // Nós que conferem quem chama: um workflow que passa por um deles tem guarda.
    nosGuarda: ['@blokjs/auth', '@blokjs/auth-verify', '@blokjs/auth-session', 'auth/require-user', 'auth/session'],
  },
  migracoes: [],
  drizzle: [],
  exigirRls: false,
  tabelasSemRls: [],
  // Abertas de propósito: saúde e as rotas de exemplo dos workflows de demonstração.
  publicas: ['/health', '/healthz', '/ready', '/metrics'],
  sinais: [
    // Confere quem chama.
    { id: 'login', tipo: 'guarda', funcoes: ['requireAuth', 'authKitMiddleware', 'verifyPassword'] },
    { id: 'trace-auth', tipo: 'guarda', funcoes: ['authorizeTraceRequest', 'authorizePolicyRequest', 'authorize'] },
    { id: 'segredo', tipo: 'guarda', funcoes: ['timingSafeEqual'] },
    // Pede cuidado: código montado em tempo de execução.
    { id: 'eval', tipo: 'perigo', funcoes: ['Function', 'eval', 'runInNewContext', 'runInContext'] },
    { id: 'processo', tipo: 'perigo', funcoes: ['spawn', 'exec', 'execSync', 'spawnSync', 'execFile'] },
  ],
  regras: [
    { id: 'eval-sem-guarda', titulo: 'roda código montado em tempo de execução sem conferir quem chama', gravidade: 'alto', em: ['rota'], tem: ['eval'], semNenhum: ['login', 'trace-auth', 'segredo'] },
    { id: 'processo-sem-guarda', titulo: 'abre processo do sistema sem conferir quem chama', gravidade: 'alto', em: ['rota'], tem: ['processo'], semNenhum: ['login', 'trace-auth', 'segredo'] },
  ],
  profundidade: 3,
  contratos: { pasta: 'docs/contratos', testes: ['core/runner/tests', 'triggers/http/tests'].filter(existe) },
};

// Sem a pasta de contratos ainda: o brain mostra o código e as checagens, e os contratos entram quando a pasta existir.
if (!existe('docs/contratos')) delete config.contratos;
