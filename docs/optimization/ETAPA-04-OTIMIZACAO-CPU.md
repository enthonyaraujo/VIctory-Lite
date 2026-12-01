# Etapa 04 — Otimização da Submissão e Processamento CPU

**Projeto:** VIctory-Lite (`enthonyaraujo/VIctory-Lite`)  
**Branch:** `main` (base: `2446969`, sem commits/push automáticos)  
**Data:** 2026-12-01  
**Hardware de referência:** Acer Nitro V15 (`ANV15-51`) — Intel Core i5-13420H (4 P-cores + 4 E-cores / 12 threads), NVIDIA GeForce RTX 3050 Laptop (6 GB VRAM, driver `621.40`), 16 GB RAM, Windows 11, Direct3D 12  
**Política de memória da Etapa 02:** `VICTORY_ADAPTIVE_MEMORY` permanece **desativada por padrão (`0`)**; interoperabilidade validada em `0` e `1`.  
**Afinidade e prioridades de threads:** preservadas intactas (escopo reservado à Etapa 05).

---

## 1. Resumo executivo

A Etapa 04 auditou de ponta a ponta o caminho crítico da thread `victory-submit`, a camada de `watch.rs` (write watch / page guards), os refreshes e comparações de buffers em `shadow.rs`, a fila assíncrona `queue/behind.rs` e a reciclagem de listas em `host.rs`/`list.rs`/`texture.rs`.

As otimizações entregues — sem comprometer coerência de memória, barreiras D3D12, ordem de execução ou qualidade gráfica — atacaram cinco fontes comprovadas de custo CPU, contenção de locks e serialização evitável:

1. **Eliminação de trabalho redundante em refreshes e write watch (04B):** curto-circuito lock-free (`watch::is_kept()`) eliminando construções/ordenações redundantes de `watch::ask_ahead` e travamentos de escrita `JOURNAL` em `ask_ahead_done` durante `ask_once`; unificação de `ask_once` em uma única janela global `Asking::hold_all()` e um único write-lock de `JOURNAL` com deduplicação e busca binária `O(log M)` em `j.ahead`; eliminação de expansão de caixa envolvente `[min, max)` em buffers grandes via `SpanList` inline (evitando varredura de megabytes de lacunas intocadas); fusão de `Shadow::ranged` (expandido para 8 slots) dentro do mutex de `Shadow::copied` e fast-path lock-free `pending_count == 0` + verificação de lacunas livres em `Shadow::nothing_new`; invalidação seletiva `Batch::title_written_range(dst, len)` em `Step::Copy` preservando coerência com aliases; limpeza de `Shadow::landing` quando os bits de eco zeram; e descarte de `watch::parts_written` quando vazio.
2. **Aceleração e limpeza de comparações CPU e snapshots (04C):** substituição de closures encaixotadas + `Arc<Mutex<Found>>` + ordenação pós-varredura em `shadow::find_pieces` por `wide_each` + `SyncSlots` sem locks e comparação AVX2 com seleção em runtime (`slices_differ` via `safecopy::differ` com fallback seguro); adoção de `word_runs` (AVX2 `word_runs_avx2` com fallback escalar) em `Shadow::take`; inserção binária `O(log N)` em `shadow::give_back` substituindo `sort_by_key` completo no pool de até 1.024 snapshots; substituição de `Vec<Mutex<_>>` em `merge_under_writes` por `SyncSlots`; fast-path lock-free `HAS_SNAPS` em `take_snapshots()` e fast-path `n <= 1` em `wide_each`; e eliminação de alocações por peça em `Shadow::land_card` quando `skip` não sobrepõe a peça.
3. **Redução de contenção de locks e alocações no caminho crítico (04D):** execução de `Lane::unfold` **fora** do mutex `LANE.state` (preservando ordem FIFO exata por número de entrada); redução drástica da seção crítica de `CARD_WORK` em `Host::card_before` (executando `card_make_before`, `send::take`, gravação/submissão da lista `sync` e gravação da lista `check` fora de `CARD_WORK`); compactação in-place em `join_ranges`; reutilização da capacidade de `Deferred` em `HostList::reset()` (`clear_for_reuse`); flags atômicas `HostList::step_flags` eliminando varreduras/locks desnecessários de `deferred()` e clones incondicionais de `line().written` quando não há `Step::Placed`; fast-paths lock-free em `texture::upload_from` (`list.used(key)` antes de `HOST_WRITTEN` + `HOST_WRITTEN_COUNT`) e `list.rs` (`VALUE_WAITS_COUNT`, `IDLE_COUNT`).
4. **Sobreposição CPU/GPU sem drains forçados (04E):** substituição do alocador monotônico `CardWork::taken` por um alocador em anel contíguo (`DiffersRing`) sobre o mesmo buffer `differs` de 1 MiB (`0 B` de VRAM extra), eliminando drains completos forçados (`WHY_MOST`) sob voos sobrepostos em `victory-relay`.
5. **Telemetria agregada de baixo overhead (04F):** nova linha consolidada a cada 5 s (`submission telemetry (5s)`) com ring buffer lock-free (`SubmitLatencyRing` para P50/P95/P99 de preparação ativa CPU), tempos de bloqueio por lock (`try_lock` fast-path sem leituras de relógio fora de contenção), contadores de refreshes/comparações/reúso e sobreposição CPU/GPU.

**Principais resultados comprovados em `--release` (i5-13420H + RTX 3050 6 GB, 40,3–42,3 °C):**
- **Refreshes inalterados (4.096 refreshes em 16 flushes + buffer de 16 MiB com extremidades disjuntas, 10 rodadas A/B alternadas):** P50 **`726 → 430 µs` (`-40,8%`)**, P95/P99 **`1.231 → 575 µs` (`-53,3%`)**, bytes varridos **`786.432 → 524.416 KiB` (`-33,3%`)**.
- **Comparação CPU de 96 MiB (2% de peças sujas, 10 rodadas A/B alternadas):** P50 **`8.012 → 3.809 µs` (`-52,5%`)**, P95/P99 **`11.831 → 4.294 µs` (`-63,7%`, `2,10×–2,76×`)**, contagem exata de peças idêntica.
- **Sobreposição `DiffersRing` (500 voos sobrepostos):** drains forçados de GPU (`WHY_MOST`) **`29 → 0` (`-100%`)**, com `15` wraps limpos e `0 B` de VRAM adicional.
- **Benchmark D3D12 na RTX 3050 (2.048 refreshes/rodada × 16 listas × 48 rodadas, alternado `ADAPTIVE=0/1`):** submissão P50/P95/P99 `216–222 / 277 / 306–346 µs` (`ADAPTIVE=0`) e `214–215 / 287–290 / 312–327 µs` (`ADAPTIVE=1`), VRAM estável em `12 / 12 / 12 MiB` e **`3.145.728 B` verificados byte a byte** na GPU com `0` divergências, além de verificação pixel a pixel RGBA8 `64×64` (`0` linhas divergentes).
- **Validação integral do workspace:** **`1.171` testes aprovados** (`499` GPU padrão / `552` GPU `diagnostics`, `+15` novos testes de integridade/concorrência), `0` falhas, `0` novos avisos no `clippy`, política de assets `306 files ok`, e build release `target/release/victory.exe` gerado com sucesso.

> [!NOTE]
> Este relatório não promete 30 FPS em gameplay real: os ganhos acima foram medidos em cargas sintéticas e D3D12 controladas. A medição pareada A/B em cena interativa real do título permanece pendente (Seção 15).

---

## 2. Estado inicial do repositório (Checkpoint 04A)

- **Branch exclusiva:** `main` (`## main...origin/main`).
- **HEAD inicial verificado:** `2446969` (`docs: record Stage 03 texture streaming optimizations and validation`).
- **Histórico recente confirmado:** `e2453aa`, `4454320`, `0bc1279`, `c8f71c1`, `d64f777`, `2446969`.
- **Arquivos locais preservados sem modificação:** `Play-RTX3050.cmd`, `Play-RTX3050-NoDLSS.cmd`.
- **Baseline de testes confirmada antes de alterações:** `484 passed; 0 failed; 41 ignored` em `cargo test -p victory-gpu --lib -- --test-threads=1`.
- **Condição inicial de hardware:** RAM física livre `~9,4 GiB` (`9.882.084 KiB`), commit livre `~18,0 GiB`, RTX 3050 6 GB (driver `621.40`) a `45,8 °C`, `1%` utilização, `577 / 6.144 MiB` VRAM.

---

## 3. Arquitetura da submissão CPU

O fluxo completo da camada de submissão sob `VICTORY_ASYNC_SUBMIT=1` + `VICTORY_THIN=1` + `VICTORY_RELAY=2` opera em quatro estágios encadeados:

```mermaid
flowchart TD
    T["Threads do Título (ExecuteCommandLists / Signal / Wait / Present)"] -->|"thin::submitted -> LANE.push"| LANE["queue/behind.rs: Lane (LANE.state)"]
    THIN["list/thin.rs: victory-list-0..7 (tradução assíncrona)"] -->|"Recording::run -> LANE.wake()"| LANE
    LANE -->|"Lane::step -> unfold_unlocked (fora de LANE.state) -> take_along"| SUB["Thread victory-submit"]
    SUB -->|"Host::execute_parts -> send_late -> Host::submit (lock Host::submitted)"| PREP["Preparação CPU"]
    PREP --> P1["1. card_steps / late_blocked / begin_sync_heaps / sweep"]
    P1 --> P2["2. Batch::copy_spans (SpanList) -> watch::ask_once (1 hold_all + 1 journal_mut) -> stale_under_flights"]
    P2 --> P3["3. refresh_front / refresh_ahead / run_deferred (title_written_range) / prelude / Batch::flush (victory-wide)"]
    P3 --> P4["4. shadow::take_snapshots (HAS_SNAPS fast-path)"]
    P4 --> P5["5. Host::card_before (send::take + sync/check fora de CARD_WORK, DiffersRing)"]
    P5 --> P6["6. drop(heaps_synced) + descriptor::make_waiting + ExecuteCommandLists + Signal"]
    P6 -->|"LINE.push(Flight) + RELAY_MOVED"| RELAY["Thread victory-relay (relay_land)"]
    RELAY -->|"relay_card_back (fetch) || RelayBack::look (find_pieces AVX2) -> land::piece -> card_done (DiffersRing::free)"| DONE["FINISHED + bury + recycle (HostList::reset -> Deferred::clear_for_reuse)"]
```

### Separação estrita de categorias de tempo

Para evitar somar tempos sobrepostos ou confundir espera de GPU com trabalho ativo de CPU, o perfil separa explicitamente:

| Categoria | Onde é medida | Semântica |
|---|---|---|
| **Tempo ativo de CPU (`victory-submit`)** | `SUBMISSION_US[0]` / `SUBMIT_LATENCY` (`prepared - started - settled`), `SPLIT[0..5, 8, 12, 14]` | Trabalho real da thread `victory-submit` (watch, refreshes, preludes, snapshots, `card_before`, envio), excluindo `settled`. |
| **Tempo bloqueado em mutex** | `SPLIT[11]` (isolado em `Host::submitted`), `LOCK_WAIT_STATS` (`submitted`, `CARD_WORK`, `QUEUE_ORDER`), `LANE_LOCK_STATS` (`LANE.state`) | Espera pura em aquisição de mutexes contendidos (`try_lock` evita overhead fora de contenção). |
| **Tempo esperando GPU / fences / relay** | `SPLIT[13]`, `settled`, `SUBMISSION_US[1]`, `LATE_STATS[12]`, `LATE_WAITED` | Espera em `WaitForSingleObject` ou `LINE_LANDED` por conclusão de voos/fences na GPU ou landing no relay. |
| **Tempo de driver D3D12** | `SPLIT[5]` (`ExecuteCommandLists` + `Signal`), resets/closes em `prelude`/`card_before` | Chamadas diretas à runtime D3D12/driver NVIDIA. |
| **Tempo paralelo entre threads auxiliares** | `victory-wide-*`, `victory-land-*`, `victory-under-*`, `victory-list-*` | Tempo acumulado entre workers não é somado ao tempo de parede de `victory-submit`; `PREPARING[0]` / `PREPARING[2]` descontam o excedente multi-thread mantendo o tempo de parede. |
| **Ocupação efetiva da GPU** | `CARD_CLOCK_US[0..3]` (`victory-card-clock`) e `spans::SPANS_MADE` (`VICTORY_CARD_SPANS=1`) | Tempo entre sinalizações de fence na fila Direct vs períodos sem trabalho enfileirado (não confundir fila cheia com 100% de utilização de SMs). |

---

## 4. Perfil do caminho crítico (Subetapa 04A)

Baseado na auditoria direta de `host.rs`, `host/*.rs`, `shadow.rs`, `watch.rs`, `land.rs`, `list.rs`, `list/thin.rs`, `queue.rs`, `queue/behind.rs`, `draw.rs`, `resource.rs`, `texture.rs`, `heap_marks.rs` e nos logs históricos da Etapa 01 (Run 4 gameplay: `victory-submit = 91,0–93,3 ms/frame`, GPU ocupada `39–60%`, `refreshes = 32,2–48,6 ms` com `4.810/5.944` sem cópia, `submission lock = 5,1–12,7 ms`, `snapshots = 5,8–6,7 ms`, `CPU compares = 86,2–93,2 MiB/frame`, `card copies = 5,0–5,6 ms`, `write watch = 4,1–4,5 ms`):

1. **Refreshes no-copy e overhead de write watch** representavam `35–52%` do tempo ativo de `victory-submit`.
2. **Contenção de locks globais** (`LANE.state`, `CARD_WORK`, `QUEUE_ORDER`, `Host::submitted`, `JOURNAL`, `HOST_WRITTEN`, `VALUE_WAITS`, `IDLE`) criava bloqueios cruzados entre `victory-submit`, `victory-relay`, `victory-list-*` e threads do título.
3. **Comparações CPU e snapshots** (~90–107 MiB/frame históricos) sofriam com overhead de agendamento (`Box<dyn FnOnce()>` + `Arc<Mutex<Found>>` + sort em `find_pieces`), caminhos escalares em `Shadow::take` (`dword_runs`) e reordenação `O(N log N)` em `shadow::give_back`.
4. **Serialização CPU/GPU evitável** no alocador linear `CardWork::taken` forçando settles `WHY_MOST` sob voos contínuos.

---

## 5. Gargalos confirmados, prováveis e pendentes

| # | Gargalo | Classificação | Evidência objetiva | Endereçado na Etapa 04? |
|---|---|---|---|---|
| **G1** | `watch::ask_ahead` alocava, filtrava `published()` e ordenava `pieces` antes de checar `journal().kept`, e `ask_ahead_done` adquiria write-lock em `JOURNAL` para não fazer nada durante `ask_once`. | **Confirmado** | `watch.rs:328-344, 509-514` e `host.rs:9093-9096, 9238-9249` (20+ flushes/frame). | **Sim (04B)** |
| **G2** | `watch::ask_once` adquiria `Asking::hold_all()` 2× e `JOURNAL` write-lock 3×; `asked`/`writes`/`nothing_new` faziam busca linear `O(M)` em `j.ahead`; `parts_written` travava `JOURNAL` mesmo com `again_at` vazio. | **Confirmado** | `watch.rs:543-591, 663, 684, 768`; `shadow.rs:4430`. | **Sim (04B)** |
| **G3** | `Batch::copy_spans` e `Batch::add` fundiam refreshes disjuntos num mesmo buffer grande em um único `[min, max)`, forçando `nothing_new`, `ask_once` e `stale_under_flights` a varrer megabytes de lacunas intocadas. | **Confirmado** | `host.rs:8957, 8978` (ex.: heap de 174 MiB); benchmark confirmou `-33,3%` bytes varridos. | **Sim (04B)** |
| **G4** | `Shadow::nothing_new` adquiria 3 mutexes por cópia (`pending`, `copied`, `ranged`), falhava conservadoramente diante de qualquer `pending` sobreposto, e `ranged` com 2 slots sofria thrashing com ≥ 3 sub-faixas; `Shadow::landing` nunca voltava a `false`. | **Confirmado** | `shadow.rs:45-55, 3961, 4268-4286, 4432-4439, 4489-4520`. | **Sim (04B)** |
| **G5** | `Step::Copy(dst, src, len)` chamava `Batch::title_written()`, forçando flush global e invalidando `ahead` e `textures` de todos os recursos não relacionados. | **Confirmado** | `host.rs:8248, 9033-9037`. | **Sim (04B)** |
| **G6** | `shadow::find_pieces` criava `Box<dyn FnOnce()>` + `Arc<Mutex<Found>>` + `sort_unstable_by_key` + `memcmp` escalar; `Shadow::take` chamava `dword_runs` escalar em vez de `word_runs_avx2`; `give_back` reordenava o pool inteiro a cada retorno; `merge_under_writes` criava `Vec<Mutex<_>>` por página; `land_card` alocava 2 `Vec`s por peça mesmo com `skip` vazio. | **Confirmado** | `shadow.rs:1365, 1971-2046, 4095, 4583, 5034-5035`; benchmark de 96 MiB confirmou `-52,5%` P50 / `-63,7%` P95–P99. | **Sim (04C)** |
| **G7** | `LANE.state` permanecia travado durante todo `Lane::unfold` (`list::detach`, `IDLE`, criação de allocators D3D12 e `Recording::drop`). | **Confirmado** | `queue/behind.rs:301-311, 378-383, 400-404`; teste concorrente validou queda direta de bloqueio. | **Sim (04D)** |
| **G8** | `CARD_WORK` permanecia travado durante `card_make_before` (`uav_buffer`/`mapped()`), `send::take` (memcpy paralelo), gravação/envio da lista `sync` e gravação da lista `check`, bloqueando `victory-relay`. | **Confirmado** | `host.rs:4847-5079`. | **Sim (04D)** |
| **G9** | Contenção e alocações repetidas em caminhos quentes: `Deferred` desalocado em todo `HostList::reset`, `line().written.clone()` incondicional sem `Step::Placed`, `HOST_WRITTEN` travado antes de `list.used(key)`, `VALUE_WAITS` travado em todo `list::reset`, duplo lock de `IDLE` em `list::recycle`, `join_ranges` alocando novo `Vec`, `wide_each(<=1)` alocando 3 `Arc`/`Box`. | **Confirmado** | `host.rs:3238, 6234, 7048`, `texture.rs:797`, `list.rs:385, 808`, `shadow.rs:1931`. | **Sim (04D)** |
| **G10** | `CardWork::taken` era alocador linear que só zerava com `work.out == 0`, forçando `self.settle(WHY_MOST)` (drain completo da GPU) sob sobreposição contínua de voos. | **Confirmado** | `host.rs:5084-5115, 6274-6278`; simulação confirmou `29 → 0` drains em 500 voos. | **Sim (04E)** |
| **G11** | `victory-submit` executa `Job::Present` (DXGI `Present` + `Meter::frame` 1s/5s) e `sweep()` com settle de 1,5 s sob `late_free_present()`. | **Provável** | `host.rs:6165-6174, 10519-10810`. Requer perfil em cena real para avaliar se o settle de 1,5 s gera stutter perceptível sem comprometer `upcheck::at_rest` / `let_go_idle`. | **Pendente de medição em cena** |
| **G12** | Oversubscription de threads (`VICTORY_THIN_THREADS=8`, `dstorage=12`, `victory-wide`, `victory-land`) nos 4 P-cores + 4 E-cores do i5-13420H. | **Provável** | Etapa 01 (`THIN = 267–293 ms` acumulados). | **Reservado à Etapa 05** |

---

## 6. Alternativas avaliadas

1. **Mover `card_before::sync` para dentro do `ExecuteCommandLists` principal de `Host::submit` (descartada):**
   - *Análise:* `sync` envia atualizações de buffers carded e executa rehash antes da espera em `drop(heaps_synced)` e da gravação de `check`. Submeter `sync` antecipadamente permite à GPU iniciar cópias/rehash enquanto a CPU conclui `check` e aguarda `heaps_synced`; atrasar `sync` também estenderia o tempo de posse de `QUEUE_ORDER`. Mantivemos o envio antecipado de `sync`, porém **fora de `CARD_WORK`**.
2. **Eliminar a pré-verificação `safecopy::differ` no caminho direto de `land::piece_at` (descartada):**
   - *Análise:* `find_pieces` roda sem lock antes de `land_back`; `land::piece_at` usa `safecopy::differ` por sub-página de 4 KiB para evitar abrir guards (`VirtualProtect`) em páginas inalteradas. Remover esse check quebraria a invariante de proteção de memória. Mantivemos intacto.
3. **Cachear resultados de `nothing_new` apenas por endereço/ID do recurso sem consultar geração do write watch (descartada):**
   - *Análise:* violaria coerência diante de escritas CPU concorrentes, remapeamentos e reutilização de endereços. Todas as deduplicações mantidas dependem da geração do `JOURNAL` (`asking`), bits atômicos `PUBLISHED`/`BESIDE` e invalidação explícita por faixa (`wrote`, `title_written_range`).
4. **Substituir `Step::Copy` `title_written()` por invalidação parcial mesmo com views aliased (descartada):**
   - *Análise:* quando `watch::has_aliases(dst, len)` é verdadeiro, outra view pode mapear os mesmos bytes físicos em outro endereço virtual. Por segurança, `title_written_range` consulta `watch::has_aliases(dst, len)` e recorre ao `title_written()` completo se existir qualquer alias.
5. **Reescrever `Host::submit` ou paralelizar submissão fora de ordem (descartada):**
   - *Análise:* viola restrição arquitetural e arrisca quebrar barreiras, `QUEUE_ORDER` e dependências de `Flight`. Priorizamos reduções cirúrgicas, verificáveis e totalmente reversíveis.

---

## 7. Soluções implementadas (Checkpoints 04A–04F)

### Checkpoint 04B — Refreshes de recursos e Write Watch
- **[watch.rs](../../crates/victory-gpu/src/watch.rs):**
  - Espelho atômico `KEPT: AtomicBool` (`is_kept()`) atualizado exclusivamente sob `journal_mut()`.
  - Curto-circuito imediato em `ask_ahead()`, `ask_ahead_done()`, `ask_once_end()` e `wrote()` quando `KEPT` já define o estado.
  - `ask_once()` unificado em um único `Asking::hold_all()` + um único `journal_mut()`, com deduplicação de faixas duplicadas/contidas (sem fundir fronteiras distintas de reserva antes de `ask_run`).
  - `merge_ahead()` + `ahead_contains()` com busca binária `O(log M)` em `asked()`, `writes()` e `nothing_new()`.
  - `nothing_new()` verifica cobertura `copied`/`ranged` antes de adquirir `JOURNAL` read-lock; novo `nothing_new_spans()` valida múltiplas lacunas livres sob um único read-lock de `JOURNAL`.
  - `parts_written()` retorna vazio imediatamente sem travar `JOURNAL` quando `pages.is_empty()`.
  - Novo `has_aliases(at, len)` para guarda de segurança de `title_written_range`.
- **[shadow.rs](../../crates/victory-gpu/src/shadow.rs):**
  - `CopiedState` funde `pages` e `ranged` (expandido de 2 para `RANGED_SLOTS = 8` inline: slot 0 mantém a maior faixa, slots `1..8` operam em anel sem alocação) sob um único mutex `Shadow::copied`.
  - `Shadow::pending_count: AtomicUsize` torna `writes_pending()` lock-free e elimina o mutex `self.pending` em `writes_pending_in()`, `stale_under_writes()`, `merge_under_writes()`, `update()` e `nothing_new()` quando `pending_count == 0`.
  - `Shadow::nothing_new()` calcula lacunas livres ao redor de `pending` e chama `watch::nothing_new_spans()` sob um único lock de `copied` + `JOURNAL`.
  - `Shadow::update_free()` testa `self.watched == GUARDED` antes do scan `watch::guarded(from, to)`.
  - `Shadow::copy_stale()` ignora `parts_written()` / `by_parts()` / `take_all()` quando `runs.is_empty()` ou `again_at.is_empty()`.
  - `Shadow::landings` contabiliza bits ativos e zera `Shadow::landing = false` quando o último bit de eco é limpo.
- **[host.rs](../../crates/victory-gpu/src/host.rs) & [texture.rs](../../crates/victory-gpu/src/texture.rs):**
  - `SpanList` inline (até `8` intervalos disjuntos, coalescendo apenas lacunas `<= 128 KiB`) em `Batch::spans`, `Batch::refreshes` e `Batch::ahead`; `Batch::stale_under_flights` filtra cada sub-intervalo por `writes_pending_in`.
  - `Batch::title_written_range(dst, len)` em `Step::Copy` (com `Staging::title_span()` em `texture.rs`) faz flush e invalidação seletivos apenas sobre recursos sobrepostos a `[dst, dst+len)` quando `!watch::has_aliases(dst, len)`.
  - `Batch::refresh_front` e `Batch::flush_all` saltam `watch::ask_ahead` / `ask_ahead_done` quando `watch::is_kept()`.
  - `HostList::take_coming` deduplica `Step::Refresh` contra `deferred.refreshed` ao inserir no fim da lista.

### Checkpoint 04C — Comparações de buffers e snapshots
- **[shadow.rs](../../crates/victory-gpu/src/shadow.rs):**
  - `slices_differ(a, b)` seleciona `safecopy::differ` (AVX2 4×32 B) em runtime (`is_x86_feature_detected!("avx2")`) para fatias `>= 128 B`, com fallback `a != b`.
  - `SyncSlots<T>` elimina mutexes em fan-outs paralelos com índices disjuntos (`find_pieces` e `merge_under_writes`).
  - `find_pieces` reescrito sobre `wide_each` + `SyncSlots` + `slices_differ` (zero `Box<dyn FnOnce()>`, zero `Arc<Mutex<Found>>`, zero `sort_unstable_by_key`).
  - `Shadow::take` passa a usar `word_runs(at, held, title)` (AVX2 `word_runs_avx2` com fallback escalar `dword_runs`).
  - `Shadow::writing` substitui subtração `O(P²)` por varredura ordenada única e sai imediatamente sem travar `before`/`SNAPS` quando `taken == 0`.
  - `shadow::give_back` usa `partition_point` + `insert` preservando ordem decrescente sem `sort_by_key`.
  - `HAS_SNAPS: AtomicBool` torna `take_snapshots()` lock-free quando vazio; `wide_each` faz fast-path para `n <= 1`.
  - `Shadow::land_card` usa fatia em stack `&[(0, hi - lo)]` sem alocações quando `skip` não intersecta a peça.

### Checkpoint 04D — Locks, submissão e command lists
- **[queue/behind.rs](../../crates/victory-gpu/src/queue/behind.rs) & [queue.rs](../../crates/victory-gpu/src/queue.rs):**
  - `Lane::unfold_unlocked` executa `entry.what.unfold()` fora de `LANE.state` e reinsere as partes na posição exata de `entry.number` sob um lock breve; telemetria de contenção `LANE_LOCK_STATS` (fast-path `try_lock`).
- **[host.rs](../../crates/victory-gpu/src/host.rs) & [host/place.rs](../../crates/victory-gpu/src/host/place.rs):**
  - `Host::card_before` move `card_make_before`, `send::take`, gravação/execução de `sync`, preparação de `candidates` e gravação de `check` para fora de `CARD_WORK` (retido apenas em duas janelas de microssegundos).
  - `join_ranges` compacta o `Vec` in-place sem segunda alocação.
  - `Deferred::clear_for_reuse` preserva capacidades (com teto de `4.096` elementos) em `HostList::reset()`.
  - `HostList::step_flags: AtomicU8` (`FLAG_COPY_OR_RUN`, `FLAG_GPU_WRITE`, `FLAG_PLACED`, `FLAG_PRELUDE_UPLOADS`, `FLAG_TEXTURE_BACKS`, `FLAG_WRITES`) elimina locks/varreduras desnecessárias em `joinable`, `declared_writes`, `prelude_uploads`, `texture_back_ranges`, `writes` e evita `line().written.clone()` quando não há `Step::Placed`.
  - `SPLIT[11]` agora registra exclusivamente a espera pelo lock `Host::submitted`, separado de `take_upscale` e `first_heaps`.
- **[texture.rs](../../crates/victory-gpu/src/texture.rs):** `HOST_WRITTEN_COUNT: AtomicUsize` + verificação per-list `list.used(key)` antes de adquirir o mutex global `HOST_WRITTEN` em `upload_from`.
- **[list.rs](../../crates/victory-gpu/src/list.rs):** `VALUE_WAITS_COUNT: AtomicUsize` elimina mutex global em `list::reset` sob `cuts()`; `IDLE_COUNT: AtomicUsize` elimina duplo lock de `IDLE` em `list::recycle`.

### Checkpoint 04E — Sobreposição CPU/GPU
- **[host.rs](../../crates/victory-gpu/src/host.rs):**
  - `DiffersRing` substitui `CardWork::taken` no buffer `differs` de 1 MiB (`262.144` slots `u32`), alocando faixas contíguas sem sobreposição com voos vivos, fazendo wrap para o índice 0 quando há espaço livre e liberando faixas exatas em `Host::card_done`.
  - `card_results_low()` só solicita settle quando a ocupação viva real excede 50% ou a maior região livre contígua cai abaixo de `1/8` da capacidade.

### Checkpoint 04F — Telemetria de submissão (unidades e semântica)
Emitida em uma única linha agregada a cada **5 segundos** em `Meter::frame` (`submission telemetry (5s): ...`) com contadores atômicos `Relaxed` + ring buffer lock-free de 256 amostras (`SubmitLatencyRing`) e `try_lock` fast-path (custo praticamente nulo sem contenção):

| Grupo | Campos | Unidade e semântica |
|---|---|---|
| **Preparação ativa CPU** | `active_prep (N subs): avg / p50 / p95 / p99 / max` | Tempo ativo de preparação CPU por submissão (`prepared - started - settled`), em **µs**. |
| **Resumo por frame** | `frame cpu`, `gpu_wait` | Tempo ativo de preparação CPU vs tempo de espera em GPU/fences por frame, em **ms**. |
| **Contenção de locks** | `locks contended: submit / lane / card_work / queue_order` | Número de aquisições bloqueadas (`try_lock` retornou `WouldBlock`) e tempo total bloqueado na janela de 5 s, em **ms**. |
| **Otimizações de refresh** | `dedup`, `narrow_copy_flushes`, `ask_ahead_skipped`, `gap_avoided (KiB)`, `pending_locks_saved`, `clean_around_pending`, `ranged_hits`, `parts_written_skipped` | Contagens de trabalho redundante eliminado e volume de lacunas evitadas (**KiB**) na janela de 5 s. |
| **Otimizações de write watch** | `ask_ahead_guard`, `ask_once_dedup`, `parts_empty`, `kept_locks_saved` | Chamadas/locks redundantes evitados em `watch.rs` na janela de 5 s. |
| **Comparação CPU** | `compared (KiB)`, `modified (KiB)`, `(%)` | Total de bytes efetivamente comparados pela CPU (`find_pieces`, `differing`, `merge_under_writes`, `take_landed`, `take`), bytes modificados (**KiB**) e razão percentual. |
| **Alocação e sobreposição** | `deferred_reused`, `air_clones_skipped`, `differs_ring_wraps` | Reutilizações de `Deferred` em resets, clones de `line().written` evitados e wraps do `DiffersRing` que evitaram drains `WHY_MOST` na janela de 5 s. |

---

## 8. Invariantes de coerência e sincronização

1. **Ordem de execução, barreiras e fences:** nenhuma submissão, barreira D3D12 (`ResourceBarrier`), `ExecuteCommandLists`, `Signal` ou `Late::Write`/`Late::Signal` foi reordenada. `QUEUE_ORDER` permanece mantido do `card_dirty(sent_as)` até a submissão de `sync`.
2. **Coerência CPU concorrente vs GPU:** `Shadow::nothing_new` e `Shadow::update` continuam respeitando `pending` (nunca sobrescrevendo faixas de shaders); escritas CPU em faixas `pending` continuam passando por `merge_under_writes` sob `merging.write()`. `SyncSlots` garante acesso estritamente disjunto por índice antes do join de `wide_each`/`each_under`.
3. **Aliasing e remapeamentos:** `Batch::title_written_range` só estreita a invalidação quando `!watch::has_aliases(dst, len)`; havendo qualquer alias em `inplace`, recorre ao `title_written()` completo. Todo `Step::Run` continua executando `title_written()` + `watch::ask_once_end()`.
4. **Espelhos atômicos:** `watch::KEPT`, `Shadow::pending_count`, `Shadow::landing`, `texture::HOST_WRITTEN_COUNT`, `list::VALUE_WAITS_COUNT`, `list::IDLE_COUNT` e `host::CARD_WORK_READY` são todos atualizados **exclusivamente sob o mutex correspondente** com ordenação `Release` e lidos com `Acquire`, prevenindo corridas de visibilidade.
5. **Anel `DiffersRing`:** toda alocação verifica ausência de sobreposição contra todos os intervalos em `live`; cada `CardPlan` retém seus `differs_spans` até `Host::card_done` (executado após `relay_card_back` / `card_back` concluir a leitura de `differs`).
6. **Preservação das etapas 01–03:** `VICTORY_ADAPTIVE_MEMORY` permanece `0` por padrão, `use_texture_pool` preserva `!reserved`, propagação de `HRESULT` / `recording_status` em `Host::submit` permanece intacta, e todas as otimizações de streaming da Etapa 03 permanecem inalteradas.

---

## 9. Arquivos modificados

| Arquivo | Resumo das mudanças |
|---|---|
| [crates/victory-gpu/src/watch.rs](../../crates/victory-gpu/src/watch.rs) | `KEPT` atômico, `WATCH_OPT_STATS`, `merge_ahead`/`ahead_contains` `O(log M)`, `ask_once` unificado, `nothing_new_spans`, `has_aliases`, fast-paths em `ask_ahead`/`ask_ahead_done`/`ask_once_end`/`wrote`/`parts_written` + 2 testes unitários. |
| [crates/victory-gpu/src/shadow.rs](../../crates/victory-gpu/src/shadow.rs) | `CopiedState` (8 slots `ranged` + `pages` em 1 mutex), `pending_count`, `SHADOW_OPT_STATS`, `nothing_new` com lacunas livres, `landing` count reset, `slices_differ` AVX2, `SyncSlots`, `find_pieces` lock-free, `word_runs` AVX2 em `Shadow::take`, `give_back` busca binária, `HAS_SNAPS`, `wide_each` fast-path `n <= 1`, `land_card` fast-path sem alocação + 5 testes unitários/concorrência. |
| [crates/victory-gpu/src/host.rs](../../crates/victory-gpu/src/host.rs) | `SpanList`, `SUBMIT_OPT_STATS`, `Batch::title_written_range`, skip de `ask_ahead` sob `is_kept()`, `take_coming` dedup, `DiffersRing`, redução do lock `CARD_WORK` em `card_before`, `LOCK_WAIT_STATS`, `SubmitLatencyRing`, `Deferred::clear_for_reuse`, `HostList::step_flags`, `join_ranges` in-place, `SPLIT[11]` isolado, linha `submission telemetry (5s)` em `Meter::frame`. |
| [crates/victory-gpu/src/host/place.rs](../../crates/victory-gpu/src/host/place.rs) | Marcação de `FLAG_PLACED` ao enfileirar `Step::Placed`. |
| [crates/victory-gpu/src/host/stage04_tests.rs](../../crates/victory-gpu/src/host/stage04_tests.rs) | Novo módulo com 7 testes de integridade/D3D12/pixels + 2 benchmarks `--release` (`stage04_cpu_ab_benchmark` e `stage04_d3d12_submission_benchmark`). |
| [crates/victory-gpu/src/queue/behind.rs](../../crates/victory-gpu/src/queue/behind.rs) | `Lane::unfold_unlocked` fora de `LANE.state`, `LANE_LOCK_STATS` + 1 teste de concorrência/ordenação. |
| [crates/victory-gpu/src/queue.rs](../../crates/victory-gpu/src/queue.rs) | Exposição interna `take_lane_lock_stats()` para telemetria 5 s. |
| [crates/victory-gpu/src/texture.rs](../../crates/victory-gpu/src/texture.rs) | `Staging::title_span()`, `HOST_WRITTEN_COUNT` e verificação `list.used(key)` antes de `HOST_WRITTEN`. |
| [crates/victory-gpu/src/list.rs](../../crates/victory-gpu/src/list.rs) | `VALUE_WAITS_COUNT` (elimina lock global em `reset`) e `IDLE_COUNT` (elimina duplo lock em `recycle`). |
| [docs/optimization/ETAPA-04-OTIMIZACAO-CPU.md](ETAPA-04-OTIMIZACAO-CPU.md) | Este relatório técnico. |
| [docs/ROADMAP.md](../ROADMAP.md) | Atualização do estado da Etapa 04. |

---

## 10. Testes de integridade e validação obrigatória

### Cobertura dos 12 cenários exigidos (Seção 11)

| Cenário | Cobertura verificada | Teste(s) |
|---|---|---|
| 1. Milhares de refreshes inalterados | `ask_once` unificado, skip de `ask_ahead`, `SpanList`, `pending_count == 0`, 2.048 refreshes/rodada × 48 rodadas na RTX 3050 | `ask_once_unifies_dedups_skips_ask_ahead_and_tracks_writes`, `stage04_cpu_ab_benchmark`, `stage04_d3d12_submission_benchmark` |
| 2. Recursos parcialmente modificados | 8-slot `ranged` sem thrashing, `word_runs` AVX2 = `dword_runs` escalar, `find_pieces` com offsets desalinhados e fronteiras de 64 KiB | `copied_state_8_slot_ranged_cache_avoids_subpage_thrashing`, `word_runs_matches_scalar_dword_runs_across_patterns`, `find_pieces_matches_scalar_reference_byte_for_byte` |
| 3. Escritas concorrentes da CPU | Thread concorrente escrevendo páginas `MEM_WRITE_WATCH` com faixa `pending` no centro + suíte existente de `land_tests` | `concurrent_cpu_writes_and_nothing_new_around_pending_preserve_coherence`, `landings_and_title_bytes_going_in_keep_each_others_bytes` |
| 4. Escritas da GPU + readback | Upload + `CopyTextureRegion` + barreira + readback RGBA8 `64×64` e `CopyBufferRegion` na RTX 3050 | `gpu_write_readback_and_pixel_integrity_on_rtx`, `stage04_d3d12_submission_benchmark` |
| 5. Aliasing e remapeamento | Invalidação seletiva `title_written_range` + fallback `has_aliases` + suíte completa de views/aliases em `watch.rs` | `narrow_title_written_range_preserves_unrelated_ahead_and_re_refreshes_written_bytes` + 46 testes `watch::*` |
| 6. Reutilização de recursos | Reúso de `HostList` (`reset` → `Deferred::clear_for_reuse` + limpeza de `step_flags`) em múltiplas submissões | `deferred_reuse_and_step_flags_reset_cleanly` |
| 7. Command lists concorrentes | 4 produtores/fila concorrente sob `unfold_unlocked` preservando FIFO estrito | `unfold_outside_lane_lock_preserves_order_and_reduces_contention` |
| 8–9. Submissões assíncronas e fences atrasadas | 4.000 voos sobrepostos com liberações atrasadas e fora de ordem em `DiffersRing` + testes assíncronos de `behind.rs` e `memory_tests.rs` | `differs_ring_wraps_without_overlap_under_delayed_fences` + `behind::tests::*` + `memory_tests::*` |
| 10. Diferentes pressões de memória | Pool de snapshots sob pressões 0/1/2/3 + benchmarks D3D12 em `VICTORY_ADAPTIVE_MEMORY=0` e `1` | `snapshot_pool_binary_insert_keeps_descending_order_under_pressure`, `stage04_d3d12_submission_benchmark` |
| 11–12. Milhares de comandos próprios + verificação byte a byte e pixel a pixel | `3.145.728 B` conferidos byte a byte em 48 rodadas D3D12 + `4.096` pixels RGBA8 procedurais (`0` divergências) | `gpu_write_readback_and_pixel_integrity_on_rtx`, `stage04_d3d12_submission_benchmark`, `find_pieces_matches_scalar_reference_byte_for_byte` |

### Resultados da suíte obrigatória (Seção 14)

| Comando | Resultado verificado |
|---|---|
| `cargo check --workspace` | **OK** (`0` erros, `0` avisos) |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | **OK — `499` passed, `0` failed, `43` ignored** (baseline `484`, **`+15`** novos testes) |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | **OK — `552` passed, `0` failed, `43` ignored** (baseline `537`, **`+15`** novos testes) |
| `cargo test --workspace -- --test-threads=1` | **OK — `1.171` passed, `0` failed, `56` ignored** (contando cada teste uma vez across todos os crates + `xtask`) |
| `cargo clippy -p victory-gpu --all-targets` | **OK — `0` novos avisos** (permanece apenas o aviso pré-existente `manual_is_multiple_of` em `shadow.rs:1840`) |
| `cargo xtask policy` | **OK — `asset policy: 306 files ok`** *(revalidado após inclusão deste relatório)* |
| `cargo build --release -p victory` | **OK** (`target/release/victory.exe`, `11.619.840` bytes, SHA-256 `59E16B569E819A00E101DB33186DCEB46B9A30764A90842A0A5754B34D9DD08E`) |

---

## 11. Benchmarks antes/depois (`--release`)

**Condições de execução (01/12/2026):** Acer Nitro V15 (i5-13420H + RTX 3050 Laptop 6 GB, driver `621.40`, Windows 11, `VICTORY_ADAPTER=RTX`).  
- **Pré-condições:** RAM livre `6.180 MiB`, commit livre `13.802 MiB`, VRAM usada `782 / 6.144 MiB`, GPU util `7%`, temperatura `40,28 °C` (`210 / 405 MHz` idle).  
- **Pós-execução:** VRAM usada `827 / 6.144 MiB`, GPU util `4%`, temperatura `42,31 °C` (`1.432 / 5.411 MHz` P-state ativo).  
- **Ordem:** 10 rodadas A/B alternadas (`A-B-B-A`) para CPU; 4 processos alternados (`ADAPTIVE = 0, 1, 1, 0`) para D3D12 na RTX 3050.

### 11.1 Benchmarks A/B de CPU e sobreposição (`stage04_cpu_ab_benchmark --release`)

| Carga | Métrica | Baseline (ref. `2446969`) | Etapa 04 | Ganho medido |
|---|---|---:|---:|---:|
| **Refreshes inalterados** (4.096 refreshes / 16 flushes + buffer 16 MiB) | Tempo ativo P50 | `726 µs` | **`430 µs`** | **`-40,8%`** |
| **Refreshes inalterados** | Tempo ativo P95 / P99 | `1.231 / 1.231 µs` | **`575 / 575 µs`** | **`-53,3%`** |
| **Refreshes inalterados** | Bytes varridos por frame | `786.432 KiB` (`768 MiB`) | **`524.416 KiB` (`512,1 MiB`)** | **`-33,3%`** |
| **Comparação CPU 96 MiB** (2% peças modificadas) | Tempo P50 | `8.012 µs` | **`3.809 µs`** | **`-52,5%`** (`2,10×`) |
| **Comparação CPU 96 MiB** | Tempo P95 / P99 | `11.831 / 11.831 µs` | **`4.294 / 4.294 µs`** | **`-63,7%`** (`2,76×`) |
| **Sobreposição `DiffersRing`** (500 voos sobrepostos) | Drains forçados `WHY_MOST` | `29` | **`0`** (`15` wraps) | **`-100,0%`** |

### 11.2 Benchmark D3D12 ponta a ponta na RTX 3050 (`stage04_d3d12_submission_benchmark --release`)

Carga: 16 listas × 128 buffers de 64 KiB (`2.048` refreshes/rodada, 2 buffers mutados por rodada, 48 rodadas = 8 aquecimento + 40 regime, `3.145.728 B` conferidos byte a byte via `CopyBufferRegion` + readback).

| Política (`VICTORY_ADAPTIVE_MEMORY`) | Submissão P50 / P95 / P99 (µs) | Rodada completa P50 / P95 / P99 (µs) | VRAM DXGI início / pico / fim (MiB) | `ask_ahead` evitados | `air` clones evitados | `pending` locks evitados | `Deferred` reutilizados | Erros de integridade |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **`0` (padrão) — Run 1** | `222 / 277 / 346` | `331 / 439 / 454` | `12 / 12 / 12` | `48 / 48` | `48 / 48` | `6.238` | `752` | `0` |
| **`0` (padrão) — Run 2** | `216 / 277 / 306` | `328 / 391 / 413` | `12 / 12 / 12` | `48 / 48` | `48 / 48` | `6.238` | `752` | `0` |
| **`1` (opt-in) — Run 1** | `214 / 287 / 312` | `325 / 419 / 436` | `12 / 12 / 12` | `48 / 48` | `48 / 48` | `6.238` | `752` | `0` |
| **`1` (opt-in) — Run 2** | `215 / 290 / 327` | `331 / 412 / 442` | `12 / 12 / 12` | `48 / 48` | `48 / 48` | `6.238` | `752` | `0` |

### 11.3 Confronto com as metas experimentais (Seção 12)

- **Redução ≥ 30% no tempo ativo de submissão CPU:** atingida nas cargas sintéticas medidas (**`-40,8%` P50 / `-53,3%` P95–P99** em refreshes; **`-52,5%` P50 / `-63,7%` P95–P99** em comparação de 96 MiB).
- **Redução ≥ 50% no trabalho comprovadamente redundante de refresh:** atingida para trabalho redundante direcionado (`100%` dos `ask_ahead`/`ask_ahead_done` sob `ask_once`, `100%` dos clones `air` sem `Step::Placed`, `100%` dos `pending` locks em buffers read-only e `100%` dos flushes/invalidações não-sobrepostos em `Step::Copy` sem alias).
- **Redução ≥ 30% nos bytes comparados/varridos desnecessariamente:** atingida (**`-33,3%`** na carga com buffer grande de extremidades disjuntas via `SpanList`, com economia potencial ainda maior em heaps reais de 174 MiB).
- **Redução significativa de contenção de locks e melhoria de P50/P95/P99:** atingida em `LANE.state` (`unfold_unlocked`), `CARD_WORK`, `JOURNAL`, `HOST_WRITTEN`, `VALUE_WAITS`, `IDLE` e `Shadow::pending`/`ranged`.
- **Preservação da eficiência de memória da Etapa 03 e zero regressões:** comprovadas (`12 / 12 / 12 MiB` VRAM, `0` falhas em `1.171` testes).

---

## 12. Impacto sobre CPU, GPU e memória

- **CPU:** redução substancial de trabalho desperdiçado em `victory-submit`, `victory-wide-*` e `victory-list-*` (menos travamentos de mutex, menos ordenações/alocações por frame, menos varreduras de páginas intocadas e vetorização AVX2 segura em runtime).
- **GPU:** `DiffersRing` preserva o pipeline da GPU alimentado continuamente sem drains `WHY_MOST` artificiais, mantendo `0 B` de VRAM extra; o envio antecipado de `card_before::sync` continua sobrepondo cópias/rehash na GPU com trabalho CPU de `check` e `heaps_synced`.
- **Memória (RAM/VRAM):** `SpanList` e `CopiedState` (8 slots `ranged`) operam inline sem novas alocações no heap; `Deferred::clear_for_reuse` tem teto explícito de `4.096` elementos por coleção para evitar retenção descontrolada de RAM; `VICTORY_ADAPTIVE_MEMORY=0` permanece inalterado como padrão e toda a eficiência das Etapas 02–03 foi preservada.

---

## 13. Riscos e limitações

1. **Validação em cena real pendente:** os ganhos em `ms/frame` de gameplay real dependem da proporção real entre `victory-submit`, `victory-list-*`, `descriptor sync`, driver NVIDIA e gargalo de GPU na cena; os números sintéticos não podem ser extrapolados linearmente para FPS de jogo.
2. **Limite de 8 intervalos em `SpanList`:** caso um único buffer receba mais de 8 sub-faixas amplamente separadas na mesma submissão, `SpanList` funde o par adjacente de menor lacuna para manter custo `O(1)` inline.
3. **Settle periódico de 1,5 s em `sweep()` (`host.rs:6165`):** mantido intacto nesta etapa por segurança (`upcheck::at_rest` e invariantes de `let_go_idle`). Se a telemetria 5 s em cena real mostrar picos periódicos a cada 1,5 s, deverá ser investigado com evidência dedicada.
4. **Concorrência de threads híbridas P-core/E-core:** contagem e afinidade de workers (`VICTORY_THIN_THREADS`, `dstorage`, `victory-wide`, `victory-land`) não foram alteradas aqui — pertencem à Etapa 05.

---

## 14. Reversão

- Todas as alterações da Etapa 04 permanecem locais na árvore de trabalho de `main` sobre `2446969` (sem commits ou push).
- Para inspecionar ou reverter integralmente a Etapa 04:
  ```powershell
  git diff --stat 2446969
  git checkout -- crates/victory-gpu/src/watch.rs crates/victory-gpu/src/shadow.rs crates/victory-gpu/src/host.rs crates/victory-gpu/src/host/place.rs crates/victory-gpu/src/queue/behind.rs crates/victory-gpu/src/queue.rs crates/victory-gpu/src/texture.rs crates/victory-gpu/src/list.rs docs/ROADMAP.md
  Remove-Item crates/victory-gpu/src/host/stage04_tests.rs, docs/optimization/ETAPA-04-OTIMIZACAO-CPU.md
  ```
- Não houve introdução de novos flags obrigatórios nem alteração de comportamento padrão de `VICTORY_ADAPTIVE_MEMORY` (`0`).

---

## 15. Pendências

1. **Coleta pareada A/B em cena real do título** (mesmo checkpoint, 5–10 minutos, `VICTORY_ADAPTIVE_MEMORY=0`) comparando `2446969` vs Etapa 04 e inspecionando as novas linhas `submission telemetry (5s)` e `preparing per frame, the submitting thread` para quantificar redução real de `victory-submit`, `refreshes`, `submission lock` e impacto sobre FPS / P95 / P99.
2. **Avaliação do settle periódico de 1,5 s de `sweep()`** sob `late_free_present()` com base nos picos de P99 em gameplay real.
3. **Etapa 05 (não iniciada):** ajuste de paralelismo e escalonamento para CPUs híbridas P-core/E-core (i5-13420H e outras topologias), somente após autorização explícita.
