import { fileURLToPath } from 'node:url';
import type { BrainConfig } from '../generator/config.js';

/** O config do Blok pequeno de test/fixtures/blok: workflows em TS e JSON, nós, e o router do Studio. */
export const config: BrainConfig = {
  nome: 'blok-fixture',
  raiz: fileURLToPath(new URL('./fixtures/blok', import.meta.url)),
  partes: [{ nome: 'app', pastas: ['src'] }],
  ignorar: [/\.test\.ts$/],
  blok: {
    roteadores: [{ arquivo: 'src/trace.ts', variavel: 'router', prefixo: '/__blok' }],
    workflowsJson: ['workflows'],
    nosGuarda: ['@blokjs/auth-verify'],
  },
  publicas: [],
  sinais: [
    { id: 'trace-auth', tipo: 'guarda', funcoes: ['authorize'] },
    { id: 'eval', tipo: 'perigo', funcoes: ['eval'] },
  ],
  profundidade: 3,
};
