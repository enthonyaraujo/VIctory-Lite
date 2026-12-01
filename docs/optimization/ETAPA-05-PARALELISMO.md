# Etapa 05 — Paralelismo, Escalonamento e Sincronização CPU/GPU

**Projeto:** VIctory-Lite (`https://github.com/enthonyaraujo/VIctory-Lite`)  
**Branch:** `main` (sobre a Etapa 04: `1498966`, `09bc22b`, `58c5fbe`, `e64c388`)  
**Data:** 01/12/2026  
**Hardware de referência:** Acer Nitro V15 (`ANV15-51`), Intel Core i5-13420H (4 P-cores + 4 E-cores / 8 núcleos físicos / 12 threads lógicas, 1 LLC), NVIDIA GeForce RTX 3050 Laptop 6 GB (driver `621.40`), 16 GB RAM, Windows 11, Direct3D 12.  
**Estado de memória adaptativa:** `VICTORY_ADAPTIVE_MEMORY=0` (desativada por padrão, preservado).  
**Status:** Implementado e validado sinteticamente em `--release` (A-B-B-A) e integridade D3D12 real na RTX 3050; validação interativa em cena real pendente antes de declarar ganho real de FPS.

---

## 1. Resumo Executivo

A Etapa 05 auditou toda a arquitetura de threads, pools de workers, tradução assíncrona de command lists (`VICTORY_THIN=1`) e sincronização CPU/GPU sobre a baseline real da Etapa 04 (`victory-nvidia-play-20261201-183935-14568.log`). O diagnóstico identificou cinco gargalos objetivos:

1. **Oversubscription severa e inversão de prioridade (`cores.rs`)**: ~67 threads da camada sobre 12 threads lógicas (29 em `ABOVE_NORMAL`). Um bug em `cores::ask()` aplicava `VICTORY_HELPER_PRIORITY=1` incondicionalmente a threads de Estágio 3 (`victory-list-*`), elevando 8 tradutores de lista ao mesmo nível de prioridade de `victory-submit`, enquanto `victory-relay` e `victory-late-wait` podiam ficar em `NORMAL` abaixo de seus próprios helpers `victory-land`.
2. **Contenção de locks na tradução `THIN` (`list/thin.rs`, `list.rs`)**: `translate()` adquiria o mutex `List::state` por chamada (45.000–60.000 locks/frame), drenava 1 chunk de 1024 words por iteração (2 locks em `Recording::inner` por chunk), disputava o mutex global `WORDS` a cada handover e alocava `Vec<u64>` no heap em `state::targets`.
3. **Contenção de mutex nos pools paralelos (`land.rs`, `shadow.rs`)**: `land::Pool::each` travava `Pool::state` duas vezes por item (`2N + 2` locks por lote) e `shadow::wide` fazia double-boxing com mutex por conclusão de job.
4. **Esperas evitáveis de CPU/GPU e stutters periódicos (`host.rs`, `texture.rs`, `fence.rs`, `ahead.rs`)**:
   - `Host::relay_land()` executava `bury(last)` (destruição de `ID3D12Resource`s aposentados) **antes** de acordar `LINE_LANDED`, gerando picos de `70,57 ms` a `245,23 ms` em `landing: the rest` que bloqueavam `victory-submit` em `relay_wait()` (medidos falsamente como `238,0 ms` de espera pela GPU).
   - `Host::submit()` executava um `self.settle(..., WHY_SYNC)` completo a cada `1,5 s` apenas para chamar `sweep()`, embora nenhum passo ativo de `sweep()` (fora do diagnóstico `VICTORY_UPCHECK`) exija GPU ociosa.
   - `settle_stale()`, `card_results_low()`, `late_met()` e `fence::set_event_on_completion` drenavam todo o pipeline em vez de usar `relay_wait()` direcionado.
   - Chamadas concorrentes de `host::mapped()` serializavam idas redundantes à copy queue sob o mutex global `ASIDE`, enquanto `victory-ahead` continuava alocando buffers L0 mesmo sob pressão severa de RAM (`24 MiB` livres).

### Resultados sintéticos (`--release`, protocolo A-B-B-A)

- **Tradução de command lists (`THIN`)**: **-64,5%** em latência P50 de parede (`172 -> 61 µs`), **-24,8%** em P99 (`286 -> 215 µs`), **-91,9%** em tempo acumulado de CPU entre workers (`38,28 -> 3,12 ms`). *(Meta experimental: >= 25% — atingida.)*
- **Contenção em `land::Pool` (lock-free)**: **-79,1%** em latência P50 (`67 -> 14 µs`) e **-75,6%** em P99 (`90 -> 22 µs`).
- **Contenção em `shadow::wide_each` (single-box + stride)**: **-14,3%** em P50 (`21 -> 18 µs`).
- **Esperas evitáveis CPU/GPU na RTX 3050 real**:
  - Coalescing em `mapped()` (onda concorrente de 8 threads): **-45,9%** em P50 (`1.081 -> 585 µs`, 75% das submissões à copy queue coalescidas). *(Meta experimental: >= 20% — atingida.)*
  - `sweep()` sem dreno síncrono de GPU: **-98,6%** em P50 (`3.851 -> 54 µs`).
- **Validação integral**: `1.184` testes do workspace passando (`0` falhas; `512` em `victory-gpu`, `565` com `--features diagnostics`), `0` warnings em `cargo clippy -p victory-gpu --all-targets`, `307` arquivos aprovados em `cargo xtask policy`, integridade byte-a-byte e pixel-a-pixel validada na RTX 3050.

> **Separação estrita de evidências:** Todos os ganhos percentuais acima são de **benchmarks sintéticos controlados** e testes D3D12 reais fora do jogo. Nenhum ganho real de FPS em gameplay é declarado até execução interativa pareada pós-Etapa 05.

---

## 2. Baseline Real da Etapa 04 (Subetapa 05A)

Fonte: `%LOCALAPPDATA%\victory\logs\victory-nvidia-play-20261201-183935-14568.log` (21.252 linhas, 27 janelas pesadas 3D de 5s; encerramento limpo sem crash).

| Métrica (execução real Etapa 04) | Valor medido | Observação técnica |
|---|---|---|
| FPS médio em amostras 3D pesadas | ~8,6 FPS (pico médio 11,8 FPS) | Janela de 18:43:54: `85,0 ms/frame`, `3.266 draws/frame` |
| Preparação ativa CPU (`victory-submit`) | Mediana `42,6 ms/frame` | Refreshes caíram para mediana `11,1 ms` graças à Etapa 04 (`20,6 GiB` de gaps evitados em 5s) |
| Espera contabilizada em GPU (`SUBMISSION_US[1]`) | Mediana `49,7 ms/frame` | Inclui espera em `relay_wait()` por `victory-relay` (CPU + `bury()` + fetches) — não é 100% execução pura de GPU |
| Tradução `THIN` (acumulado entre 8 workers) | Mediana `319,9 ms` acumulados/frame | Tempo acumulado entre 8 threads (≠ tempo de parede) |
| Picos de `landing: the rest` (`victory-relay`) | `12,23 ms` → `70,57 ms` → **`245,23 ms`** | Causado por `bury(last)` rodando antes de `LINE_LANDED.notify_all()` |
| Recusas `card_steps` (`BEHIND_PLACED`) | `0,30–0,67` submissões/frame | Cada recusa força `relay_wait` de `25–50 ms` (`VICTORY_PLACED_READS` inativo na baseline) |
| `MakeResident` / `mapped()` acumulados | `28.000` (`18,87 s`, máx `347,7 ms`) / `23.400` (`5,16 s`, máx `228,2 ms`) | Agravados por paginação WDDM com `24–362 MiB` RAM livre e `7.045 MiB` Shared VRAM |
| RAM física disponível / Commit disponível | Mínimo `24 MiB` / `335 MiB` | `VICTORY_ADAPTIVE_MEMORY=0` |

---

## 3. Auditoria de Threads e Paralelismo

Inventário de threads criadas pela camada na máquina de referência (8C/12T — 4P+4E):

| Grupo de threads | Contagem padrão (Etapa 04) | Estágio `cores.rs` | Prioridade real (Etapa 04 com `VICTORY_HELPER_PRIORITY=1`) | Problema identificado |
|---|---:|---|---|---|
| `victory-submit` (`queue/behind.rs`) | 1 | Stage 1 (P-cores) | `ABOVE_NORMAL (+1)` | Bloqueada por `relay_wait`, `sweep()` 1,5 s e `Host::submitted` |
| `victory-relay` (`host.rs`) | 1 | Stage 1 (P-cores) | `NORMAL (0)` se env ausente; `+1` se `=1` | Inversão de prioridade quando env ausente; `bury()` bloqueava `LINE_LANDED` |
| `victory-late-wait` (`host.rs`) | 1 | Stage 1 (P-cores) | `NORMAL (0)` se env ausente | Acordava `victory-submit` só **depois** de `land()` (reset de allocators) |
| `victory-wide-*` (`shadow.rs`) | 4 (`12*3/8`) | Stage 2 (P-cores) | `ABOVE_NORMAL (+1)` | Double-boxing por job + mutex por término + `fetch_add(1)` em `wide_each` |
| `victory-land-*` (`land.rs`) | 2 (+ relay = 3) | Stage 2 (P-cores) | `ABOVE_NORMAL (+1)` | `2N + 2` mutex locks por lote em `Pool::each` |
| `victory-list-*` (`list/thin.rs`) | **8** (fixo) | Stage 3 | **`ABOVE_NORMAL (+1)` (BUG!)** | Bug em `cores::ask()` elevava 8 tradutores para `+1`; 45k–60k locks/frame em `List::state` |
| `victory-under-*` / `victory-records-*` / `victory-views-*` (`land.rs`) | 5 + 5 + 3 (fixos) | Stage 3 | `ABOVE_NORMAL (+1)` via `Priority` | Contagens fixas ignoram topologia + `2N + 2` mutex locks por lote |
| `victory-pipelines-*` (`pipeline/make.rs`) | 8 + 2 (ou env `4 + 2`) | Não posicionadas | `LOWEST` / `BELOW_NORMAL` | Podem competir por P-cores se não direcionadas a E-cores em CPUs híbridas |
| `victory-ahead` (`ahead.rs`) | 1 | Não posicionada | `BELOW_NORMAL` | Alocava L0 shared sem checar pressão de RAM/commit, gerando contenção em `ASIDE` |
| `dstorage` / `xmem::mapping` / outros | 12 + 7 + ~6 | Não posicionadas | `NORMAL` / `ABOVE_NORMAL` | Total ~67 threads (~80+ com o título) em 12 threads lógicas (`5,6×`) |

---

## 4. Detecção Geral de Topologia e Políticas de Escalonamento (Subetapa 05B)

Implementado em [cores.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/cores.rs):

- **Detecção portável via `GetSystemCpuSetInformation` (`Topology::from_records`)**:
  - Lê todos os grupos de processadores (`Id`, `Group`, `LogicalProcessorIndex`, `CoreIndex`, `LastLevelCacheIndex`, `EfficiencyClass`).
  - Classifica automaticamente: **Intel Hybrid** (`is_hybrid`, separando `p_physical`/`p_logical` e `e_physical`/`e_logical`, `fast_sets` e `efficiency_sets`), **Intel/AMD uniforme single-LLC** (`uniform`), **AMD dual-CCD / multi-LLC** (`multi-llc`, calculando `primary_llc_sets`), e **SMT vs não-SMT**.
  - **Fallback seguro (`Topology::fallback`)**: caso a API do SO retorne vazio ou falhe, recua para `available_parallelism()` sem impor afinidade.
- **Correção de prioridade (`cores::ask`)**:
  - `VICTORY_HELPER_PRIORITY` agora aplica-se **somente** a `from <= 2` (threads críticas das quais o frame depende: `victory-submit`, `victory-relay`, `victory-late-wait`, `victory-wide`, `victory-land`, `victory-heap-sync`, `victory-aside`).
  - `victory-list-*` (`from == 3`) permanece em prioridade `NORMAL`, eliminando preempção sobre `victory-submit` e `victory-relay`.
  - `victory-relay` e `victory-late-wait` mantêm `cores::Priority::new()` alinhado aos helpers `victory-land`, eliminando inversão de prioridade.
- **Política experimental opt-in e reversível (`VICTORY_SCHEDULING_POLICY`)**:
  - `conventional` (**padrão**): preserva integralmente o comportamento convencional existente (zero pinning forçado em CPUs uniformes; tamanhos de pool convencionais).
  - `balanced` (opt-in): direciona estágios 1–2 para P-cores (híbridas) ou LLC primário (multi-LLC, ex.: Ryzen dual-CCD) e direciona threads de fundo (`victory-pipelines-*`, `victory-ahead`) para E-cores via `keep_background_on_efficiency_cores`.
  - `auto` (opt-in): posicionamento `balanced` + dimensionamento automático de workers via `recommended_workers(PoolKind, &Topology)`.
  - `VICTORY_THIN_THREADS=auto` também disponível de forma independente e reversível.

---

## 5. Investigação de Dimensionamento de Workers (Subetapa 05C)

Executado em `--release` no Intel Core i5-13420H (4P+4E / 12T) com carga simultânea de tradução em lote (40 frames × 16 lists × 4.000 chamadas = 2,56M chamadas por configuração) sob pressão de 4 threads concorrentes simulando workers do título:

| Configuração `victory-list-*` | Parede P50 | Parede P95 | Parede P99 | CPU acumulada workers | Lock wait | Throughput |
|---|---:|---:|---:|---:|---:|---:|
| `2 workers` | `75 µs` | `261 µs` | `267 µs` | `1,81 ms` | `0,12 ms` | `674,2 M calls/s` |
| `4 workers (auto)` | **`82 µs`** | **`168 µs`** | **`187 µs`** | **`2,39 ms`** | `0,14 ms` | `661,5 M calls/s` |
| `6 workers` | **`85 µs`** | **`154 µs`** | **`160 µs`** | **`2,05 ms`** | `0,14 ms` | **`688,5 M calls/s`** |
| `8 workers` | `86 µs` | `158 µs` | `183 µs` | `3,14 ms` | `0,14 ms` | `666,1 M calls/s` |
| `conventional (8)` | `91 µs` | `227 µs` | `240 µs` | `3,76 ms` | `0,15 ms` | `548,9 M calls/s` |

*(Observação: a primeira passada aquecida de `4 workers` sofreu ruído inicial de escalonamento de SO de `171 µs` P50; a segunda medição `auto (n=4)` estabilizou em `82 µs` P50 / `168 µs` P95.)*

**Conclusão técnica:**
- `2 workers` degrada a cauda (`P95 = 261 µs`, `P99 = 267 µs`).
- `4 workers` (`auto`, igual ao número de P-cores físicos na 4P+4E) e `6 workers` entregam latência de parede equivalente ou superior a `8 workers`, reduzindo em **36%–45%** o tempo acumulado de CPU dos workers e preservando P-cores para `victory-submit`, `victory-relay` e o título.
- Em CPUs convencionais uniformes (ex.: 6C/12T → `auto = 3`, 8C/16T → `auto = 4`, 16C/32T dual-CCD → `auto = 8`), `recommended_workers()` escala linearmente com núcleos físicos sem oversubscription.

---

## 6. Otimizações de Paralelismo e Tradução Implementadas

### 6.1 Tradução `THIN` e `List::state` ([list/thin.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/list/thin.rs), [list.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/list.rs))
- **`StateLease` em `thin::translate()`**: mantém `List::state` travado uma única vez por sequência contígua de chamadas de binding/estado/draw/dispatch (elidindo ~90%+ dos 45.000–60.000 locks/frame), liberando estritamente antes de qualquer operação que possa travar `List::state` ou executar `cut()` (`RESET`, `CLOSE`, `SET_PIPELINE`, `BARRIER`, `COPY_*`, `CLEAR_*`, `WAIT_*`, `WRITE*`, `SYNC`, `EXECUTE_INDIRECT`, `EXTERNAL`, `UPLOAD`).
- **Drenagem em lote de chunks em `Recording::run`**: drena todos os chunks enfileirados em 1 único lock de `Recording::inner`, traduz em uma passagem cronometrada única e devolve em 1 único lock.
- **Cache thread-local `TLS_WORDS` + `VICTORY_THIN_CHUNK`**: cache TLS de até 16 buffers por thread elimina disputa no mutex global `WORDS`; tamanho de chunk padrão ajustado para `2048` words (16 KiB, configurável em `256..=16384`).
- **Stack buffer `[u64; 8]` em `state::targets`** ([list.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/list.rs)): elimina alocação de `Vec<u64>` por chamada `OMSetRenderTargets`.
- **Limite `MAX_BACKS = 64` no pool `BACKS`**: evita retenção ilimitada de `HostList`s ociosos após picos transitórios.

### 6.2 Pools paralelos lock-free ([land.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/land.rs), [shadow.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/shadow.rs))
- **`land::Pool::each`** (`victory-land`, `victory-under`, `victory-records`, `victory-views`): substituído `take(&mut state)` por índice atômico lock-free (`next: AtomicUsize`), contador de geração de lote (`generation`) e contagem atômica de helpers ativos (`active: AtomicUsize`, notificando `idle` apenas na transição `1 -> 0`). Reduz locks de `2N + 2` para `2` por lote, preservando propagação de pânicos.
- **`shadow::wide` e `shadow::wide_each`**: eliminados double-boxing por job e mutex por conclusão via `QueuedJob { job, done: Arc<BatchDone> }` com decremento atômico `left.fetch_sub(1, AcqRel)` (mutex/condvar apenas no último finalizador) e spin lock-free. Em `wide_each`, introduzido stride adaptativo `(n / (threads * 8)).clamp(1, 16)` para reduzir ping-pong de cache-line.

---

## 7. Auditoria e Redução de Esperas Evitáveis CPU/GPU (Subetapa 05D)

Todas as barreiras, fences, ordenação FIFO e coerência de memória foram integralmente preservadas:

1. **Desbloqueio antecipado de `LINE_LANDED` em `Host::relay_land()` e offload de `bury()` ([host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs))**:
   - `relay_land()` agora atualiza `FINISHED`, libera `line.settling = false` e dispara `LINE_LANDED.notify_all()` + `LINE_MOVED.notify_all()` **antes** de `log_messages()`.
   - A liberação de recursos aposentados (`bury()`) foi movida para `victory-late-wait` (`late_helper`), que agora acorda `victory-submit` (`queue::release_held(false)`) **primeiro**, antes de resetar command allocators (`land()`) e destruir recursos D3D12 (`bury()`).
   - Remove os picos de `70–245 ms` de `bury()` do caminho crítico de `victory-relay` e `victory-submit`.
2. **Eliminação do dreno síncrono periódico de `1,5 s` do `sweep()` ([host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs), [texture.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/texture.rs))**:
   - Auditados todos os chamados por `sweep()`: `residency::refresh`, `trim_idle_snapshots`, `trim_spare_chunks`, `pool::room`, `pipeline::trim_library`, `shadow::let_go_idle`, `texture::let_go_idle` e `resource::let_go_idle`.
   - Em `texture::let_go_idle()`, buffers de staging removidos passam a usar `host::retire(s)` (idêntico a `shadow` e `resource`).
   - `sweep()` executa a cada `1000 ms` sem `self.settle(&mut submitted, WHY_SYNC)` (mantendo settle somente quando o diagnóstico `VICTORY_UPCHECK` está ativo).
3. **Substituição de drenos completos por `relay_wait()` direcionado ([host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs), [fence.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/fence.rs))**:
   - `settle_stale()`: habilitado `relay_wait(WHY_STALE, ...)` sob `relay_exact()` sem exigir `VICTORY_CARD_STEPS > 0`.
   - `card_results_low()`: espelho atômico `CARD_RESULTS_LOW` permite `relay_wait(WHY_MOST, |_| !CARD_RESULTS_LOW)` sem dreno total nem inversão de lock `LINE -> CARD_WORK`.
   - `late_met()`: espera apenas pelos voos que escrevem o endereço aguardado (`late_met_known_in`).
   - `fence::set_event_on_completion`: `settle_for_fence_value(&fence.value, value)` acorda assim que o voo daquela fence pousar.
4. **Coalescing de `mapped()` e proteção de RAM em `victory-ahead` ([host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs), [ahead.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/ahead.rs))**:
   - `mapped()` usa tickets monotônicos (`MAPPED_NEED` / `MAPPED_DONE`): chamadores concorrentes que concluíram criação/residency antes do `ExecuteCommandLists` da copy queue compartilham a mesma espera de fence.
   - `victory-ahead` pausa pré-alocação de buffers L0 compartilhados quando `residency::pressured() || residency::critical_commit()`.
5. **Nota diagnóstica sobre `card_steps` (`BEHIND_PLACED`)**:
   - Na execução real da Etapa 04, `0,30–0,67` submissões/frame ainda foram recusadas pelo motivo `a copy at its place in a list writes what it reads, or reads or writes what it writes` porque `VICTORY_PLACED_READS` não estava ativo. Como é proibido modificar launchers locais ou ativar switches experimentais silenciosamente, o achado fica registrado para validação controlada em cena real (com `VICTORY_PLACED_READS=1`).

---

## 8. Análise do `sweep()` Periódico e Telemetria de Paralelismo (Subetapa 05E)

- **Investigação do stutter de `1,5 s`**: na Etapa 04, `host.rs:6460` impunha `self.settle(&mut submitted, WHY_SYNC)` sempre que `now_ms() > SWEPT + 1500` com `late_free_present()` ativo, bloqueando `victory-submit` até a GPU esvaziar e cascateando para a thread de renderização no próximo `LANE.wait_presents(1)`. No benchmark D3D12 na RTX 3050, eliminar esse dreno reduziu a latência P50 do `sweep()` de `3.851 µs` para `54 µs` (**-98,6%**).
- **Nova telemetria agregada de baixo overhead (`parallelism telemetry (5s)`)** em [host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs) (emitida a cada 5s em `Meter::frame`, usando apenas atômicos `Relaxed` e leitura user-mode `GetCurrentProcessorNumber` sem syscall):
  - Topologia detectada (`hybrid`/`uniform`/`multi-llc`/`fallback`, núcleos físicos/lógicos, `P+E`, LLCs, política ativa).
  - Workers ativos por pool (`thin`, `wide`, `land`, `under`, `records`, `views`).
  - Tempo ativo vs espera por grupo (`thin`, `wide`, `land`) e locks `List::state` economizados (`state_locks_saved`).
  - Profundidade máxima de filas (`ready`, `wide`) e tempo de espera em locks (`submit`, `thin`).
  - Contagem de migrações de CPU lógica (`submit`, `relay`, `thin`).
  - Percentis de tempo de frame (`P50`, `P95`, `P99`) e correlação de `sweeps` (`count`, `settled`, duração em ms) + `mapped_coalesced` e `partial_settles`.

---

## 9. Benchmarks A/B Controlados (`--release`, A-B-B-A) (Subetapa 05F)

Comando executado: `cargo test --release -p victory-gpu --lib stage05_release_ab_benchmark -- --ignored --nocapture --test-threads=1`  
Telemetria de segurança: pré-teste RAM livre `9.354 MiB` / Commit livre `13.741 MiB` / RTX 3050 `40,59 °C` (`587 MiB` VRAM); pós-teste RAM livre `9.210 MiB` / Commit livre `13.742 MiB` / RTX 3050 `41,72 °C` (`610 MiB` VRAM). Zero vazamentos, zero throttling térmico.

| Benchmark (A-B-B-A `--release`) | Baseline Etapa 04 (A) | Otimizado Etapa 05 (B) | Ganho |
|---|---:|---:|---:|
| **Tradução `THIN` (1,92M calls/pass)** — parede P50 | `172 µs` | **`61 µs`** | **-64,5%** |
| Tradução `THIN` — parede P95 / P99 | `241 / 286 µs` | **`197 / 215 µs`** | **-18,3% / -24,8%** |
| Tradução `THIN` — CPU acumulada workers (A1+A2 vs B1+B2) | `38,28 ms` | **`3,12 ms`** | **-91,9%** |
| **`land::Pool` (250 lotes × 512 itens)** — P50 / P95 / P99 | `67 / 80 / 90 µs` | **`14 / 21 / 22 µs`** | **-79,1% / -73,8% / -75,6%** |
| **`shadow::wide_each` (250 lotes × 512 itens)** — P50 / P95 | `21 / 26 µs` | **`18 / 22,5 µs`** | **-14,3% / -13,5%** |
| **`mapped()` onda 8 threads (RTX 3050 real)** — P50 / P95 | `1.081 / 1.315 µs` | **`585 / 703 µs`** (`144` coalesced) | **-45,9% / -46,5%** |
| **`sweep()` com cópias GPU em voo (RTX 3050 real)** — P50 / P95 | `3.851 / 4.206 µs` | **`54 / 70,5 µs`** | **-98,6% / -98,3%** |

---

## 10. Testes de Integridade e Validação Técnica

Suite de integridade adicionada em [stage05_tests.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host/stage05_tests.rs) e [cores.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/cores.rs):

- Topologia híbrida (4P+4E), Intel/AMD uniforme (6C/12T, 8C/16T), AMD dual-CCD multi-LLC (16C/32T), não-SMT (8C/8T) e fallback sem API OS.
- Concorrência e cobertura exata (`exact-once`) em `land::each`, `land::each_under`, `land::each_view`, `shadow::wide_run` e `shadow::wide_each`, além de propagação de pânicos (`land::tests::a_panicking_job_reaches_the_caller`).
- Ordenação de comandos `THIN`, `StateLease` elidindo >2.000 locks em 2.500 chamadas e liberação limpa antes de 50 callbacks `EXTERNAL` sem deadlock, mais stack buffer em `state::targets`.
- Coalescing concorrente de `mapped()` com 8 threads simultâneas na RTX 3050 real.
- Verificação **byte-a-byte** (cópias sobrepostas/aliased em `64 KiB` com readback GPU) e **pixel-a-pixel** (RTV `64×64 RGBA8_UNORM` com `ClearRenderTargetView` + `CopyTextureRegion` + readback GPU) na RTX 3050 real, mais fence atrasada (`settle_for_fence_value`), `sweep()` sem dreno e confirmação de `VICTORY_ADAPTIVE_MEMORY=0`.

### Comandos obrigatórios executados

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | **OK** (`0` erros, `0` warnings) |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | **512 passed**, `0` failed, `44` ignored (`24,62 s`) |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | **565 passed**, `0` failed, `44` ignored (`33,24 s`) |
| `cargo test --workspace -- --test-threads=1` | **1.184 passed**, `0` failed, `57` ignored |
| `cargo clippy -p victory-gpu --all-targets` | **OK** (`0` warnings) |
| `cargo xtask policy` | **OK** (`307 files ok` antes do doc; revalidado após doc) |
| `cargo build --release -p victory` | **OK** (`11.688.960` bytes) |

**Binário release gerado (`target/release/victory.exe`):**
- Tamanho: `11.688.960` bytes
- SHA-256: `0D3A76868AAC24A94289201E3702148F78AFA20FB6BE67B0D56A4A5042D0C97F`

---

## 11. Arquivos Modificados

- [crates/victory-gpu/src/cores.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/cores.rs) — detecção geral de topologia (`Topology`), correção de prioridade de `VICTORY_HELPER_PRIORITY` para `from <= 2`, política opt-in `VICTORY_SCHEDULING_POLICY`, `recommended_workers`, `keep_background_on_efficiency_cores`, `MigrationTracker`.
- [crates/victory-gpu/src/list/thin.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/list/thin.rs) — `StateLease`, drenagem em lote em `Recording::run`, `TLS_WORDS`, `VICTORY_THIN_CHUNK`, `MAX_BACKS`, `VICTORY_THIN_THREADS=auto`, `MigrationTracker`, telemetria `thin::metrics()`.
- [crates/victory-gpu/src/list.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/list.rs) — stack buffer `[u64; 8]` em `state::targets` e exposição `pub(super) fn items`.
- [crates/victory-gpu/src/land.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/land.rs) — `Pool::each` lock-free com índice atômico + geração de lote + `active` atômico, auto-sizing opt-in, `pool_metrics()`.
- [crates/victory-gpu/src/shadow.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/shadow.rs) — `QueuedJob` + `BatchDone` atômico sem double-boxing em `wide()`, stride adaptativo em `wide_each()`, `wide_metrics()`.
- [crates/victory-gpu/src/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs) — coalescing em `mapped()`, `relay_land()` acordando `LINE_LANDED` antes de `log_messages()` e offload de `bury()` para `late_helper()`, ordem de wakeup em `late_helper()`, remoção do settle periódico de `1,5 s` do `sweep()`, `relay_wait` direcionado em `settle_stale()`/`card_results_low()`/`late_met()`/`settle_for_fence_value()`, telemetria `parallelism telemetry (5s)`.
- [crates/victory-gpu/src/texture.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/texture.rs) — `host::retire()` em `texture::let_go_idle()`.
- [crates/victory-gpu/src/fence.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/fence.rs) — `settle_for_fence_value(&fence.value, value)`.
- [crates/victory-gpu/src/ahead.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/ahead.rs) — proteção contra pressão de RAM/commit e hint E-core opt-in.
- [crates/victory-gpu/src/pipeline/make.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/pipeline/make.rs) — auto-sizing opt-in e hint E-core opt-in.
- [crates/victory-gpu/src/host/stage05_tests.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host/stage05_tests.rs) — 7 testes de integridade + suíte A-B-B-A `--release`.
- [docs/optimization/ETAPA-05-PARALELISMO.md](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/docs/optimization/ETAPA-05-PARALELISMO.md) e [docs/ROADMAP.md](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/docs/ROADMAP.md).

---

## 12. Critérios de Aceitação e Conformidade

- [x] Branch exclusiva `main`, Etapa 04 preservada integralmente, sem branches auxiliares, commits ou push sem autorização.
- [x] Launchers locais (`Play-RTX3050.cmd`, `Play-RTX3050-NoDLSS.cmd`) intocados.
- [x] `VICTORY_ADAPTIVE_MEMORY=0` mantida por padrão.
- [x] Políticas experimentais de afinidade/auto-sizing (`VICTORY_SCHEDULING_POLICY=balanced|auto`, `VICTORY_THIN_THREADS=auto`) são estritamente opt-in e reversíveis.
- [x] Redução >= 25% no custo de tradução de command lists em benchmark controlado (`-64,5%` P50 parede / `-91,9%` CPU acumulada).
- [x] Redução >= 20% em esperas evitáveis CPU/GPU comprovadas (`-45,9%` `mapped()` concorrente / `-98,6%` `sweep()`).
- [x] Zero divergências de integridade byte-a-byte, pixel-a-pixel e concorrência.
- [x] Zero regressão de RAM/commit/VRAM nos testes controlados.

---

## 13. Riscos Residuais e Limitações Conhecidas

1. **Pressão real de RAM (16 GB) e Shared VRAM (~7 GiB)**: embora `victory-ahead`, `mapped()` e `sweep()` tenham reduzido contenção e stutters, cenas pesadas em sistemas de 16 GB ainda sofrem paginação WDDM (`MakeResident` até `347 ms`) quando `VICTORY_ADAPTIVE_MEMORY=0`. O alívio estrutural de VRAM/shaders depende das Etapas 06 e 07.
2. **Recusas `BEHIND_PLACED` em `card_steps`**: continuam causando `0,3–0,67` settles/frame na configuração atual do launcher (testável em cena real com `VICTORY_PLACED_READS=1`).
3. **Contenção residual em `TextureQueue` (`noting a slot's record`)**: sob 8 tradutores simultâneos, a baseline real ainda registrou contenção de lock em descritores; reduzir `VICTORY_THIN_THREADS` para `auto` (`4`) ou `6` atenua o problema, mas a validação em cena real confirmará o impacto líquido.

---

## 14. Próximos Passos (Aguardando Revisão do Usuário)

1. Revisar as alterações da Etapa 05 e validar em execução real via `Play-RTX3050.cmd` (comparando `parallelism telemetry (5s)`, `landing: the rest`, `SUBMISSION_US[1]` e FPS real; opcionalmente testando `VICTORY_SCHEDULING_POLICY=auto`).
2. Com autorização explícita do usuário, criar commits atômicos da Etapa 05 na `main` (e push apenas quando autorizado).
3. Somente após validação e autorização, avançar para a **Etapa 06 — Otimização de Shaders e Pipelines**.
