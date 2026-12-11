import { beforeAll, describe, expect, it } from 'vitest';
import { gerar } from '../generator/index.js';
import type { Brain } from '../generator/types.js';
import { config } from './config-blok.js';

/**
 * O coletor do Blok no repositório pequeno de test/fixtures/blok. Cada regra tem um caso que acusa e um que fica
 * quieto: "POST /pedidos" passa por um nó de guarda, "GET /aberto" não.
 */
let b: Brain;
beforeAll(() => { b = gerar(config); });
const rota = (id: string) => b.rotas.find(r => r.id === id)!;
const checou = (regra: string, alvo: string) => b.checagens.some(c => c.regra === regra && c.alvo === alvo);

describe('coletor do Blok', () => {
  it('lê os workflows em TS (as três formas) e em JSON, e ignora o JSON que não é workflow', () => {
    expect(b.workflows.map(w => `${w.formato} ${w.nome}`)).toEqual(['ts aberto', 'ts agenda', 'json pedido.ler', 'ts pedidos.criar']);
  });

  it('lê o gatilho de cada workflow', () => {
    const g = Object.fromEntries(b.workflows.map(w => [w.nome, w.gatilho]));
    expect(g['pedidos.criar']).toEqual({ tipo: 'http', metodo: 'POST', caminho: '/pedidos' });
    expect(g['pedido.ler']).toEqual({ tipo: 'http', metodo: 'GET', caminho: '/pedidos/:id' });
    expect(g.agenda).toEqual({ tipo: 'cron', alvo: '0 * * * *' });
  });

  it('lê o nó de cada passo: node("x"), o valor importado e { node: "x" }', () => {
    const p = Object.fromEntries(b.workflows.map(w => [w.nome, w.passos]));
    expect(p['pedidos.criar']).toEqual(['@blokjs/auth-verify', '@app/gravar']);
    expect(p.agenda).toEqual(['@blokjs/relatorio']);
    expect(p['pedido.ler']).toEqual(['@blokjs/api-call']);
  });

  it('um gatilho HTTP vira rota; o nó de guarda conta como guarda', () => {
    expect(b.rotas.filter(r => r.origem === 'blok-workflow').map(r => r.id).sort()).toEqual(['GET /aberto', 'GET /pedidos/:id', 'POST /pedidos']);
    expect(rota('POST /pedidos').sinais.map(s => s.id)).toEqual(['no-guarda']);
    expect(checou('rota-sem-guarda', 'POST /pedidos')).toBe(false);
    expect(checou('rota-sem-guarda', 'GET /aberto')).toBe(true);
  });

  it('rotas do router do Studio: prefixo, middleware herdado e aviso do caminho calculado', () => {
    expect(b.rotas.filter(r => r.origem === 'blok-trace').map(r => r.id)).toEqual(['GET /__blok/runs']);
    expect(rota('GET /__blok/runs').sinais.map(s => `${s.id}${s.herdado ? ' (herdado)' : ''}`)).toEqual(['trace-auth (herdado)']);
    expect(checou('rota-sem-guarda', 'GET /__blok/runs')).toBe(false);
    expect(b.avisos.some(a => a.texto.includes('router.post() com caminho calculado'))).toBe(true);
  });

  it('nós: o nome de defineNode e o sinal de perigo do corpo', () => {
    expect(b.nos.map(n => n.nome).sort()).toEqual(['perigoso', 'soma']);
    expect(b.nos.find(n => n.nome === 'perigoso')!.sinais.map(s => s.id)).toEqual(['eval']);
    expect(b.nos.find(n => n.nome === 'soma')!.sinais).toEqual([]);
  });
});
