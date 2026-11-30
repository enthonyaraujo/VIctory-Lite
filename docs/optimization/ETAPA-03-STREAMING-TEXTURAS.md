# Etapa 03 — Streaming, Residência e Gerenciamento Inteligente de Texturas

**Projeto:** VIctory-Lite (`enthonyaraujo/VIctory-Lite`)  
**Branch:** `main` (base: `4454320`)  
**Hardware de referência:** Acer Nitro V15 — Intel Core i5-13420H (4P + 4E / 12 threads), NVIDIA GeForce RTX 3050 Laptop (6 GB VRAM, driver `621.40`), 16 GB RAM, Windows 11, Direct3D 12  
**Status da política adaptativa da Etapa 02:** `VICTORY_ADAPTIVE_MEMORY` permanece **desativada por padrão (`0`)**; interoperabilidade validada em ambos os modos (`0` e `1`).

---

## 1. Arquitetura atual do streaming de texturas (Subetapa 03A)

O pipeline de streaming de texturas do `victory-gpu` opera em cinco camadas coordenadas:

1. **Fila de slots bindless e descritores (`crates/victory-gpu/src/descriptor/host.rs`)**:
   - `HostHeap::textures: Mutex<TextureQueue>` mantém todos os slots de textura passíveis de indexação direta por shaders (`View::Placed` e `View::Shader`).
   - `QueueMarks` expõe o número de escrita (`write`) de cada slot em um vetor atômico lock-free para leituras rápidas sem mutex.
   - `Spans` (`HostHeap::placed`) mapeia intervalos de memória de título para slots ativos, permitindo acordar slots quando há remapeamento (`texture_slots_remapped`), escrita em páginas (`texture_slots_page_written`) ou mudança do nível mip residente (`levels_changed`, `levels_waiting`).
2. **Passada de streaming por frame (`crates/victory-gpu/src/draw.rs`)**:
   - `State::heap_textures` obtém os slots devidos (`texture_slots_due_known`), aplica orçamento de tempo (`span`) e bytes (`per_frame`), consulta mapeamento (`mapped_bytes`), verifica se o conteúdo mudou (`unchanged` / `fingerprint`), encaminha primeiros uploads para a copy queue assíncrona (`texture::ahead`) ou registra o upload na lista de comandos (`readable` → `texture::upload_from`), e devolve os resultados em lote (`Tells` → `texture_slots_told`).
3. **Recursos reservados e tiles sob demanda (`crates/victory-gpu/src/tiles.rs`, `crates/victory-gpu/src/resource.rs`)**:
   - Quando `VICTORY_LEVELS_ON_DEMAND=1` está ativo, texturas 2D grandes parcialmente mapeadas ignoram o pool convencional de texturas (`use_texture_pool` exige `!reserved`, preservando a correção da Etapa 01) e são criadas com `CreateReservedResource` (`D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE`).
   - `tiles::POOL` gerencia heaps `ID3D12Heap` de 64 MiB (`1024` tiles de 64 KiB) e `Tiled::uploaded` mapeia tiles sob demanda antes da execução da lista via `ID3D12CommandQueue::UpdateTileMappings`.
4. **Staging, detiling e transferências (`crates/victory-gpu/src/texture.rs`, `crates/victory-gpu/src/pool.rs`, `crates/victory-gpu/src/texture/ahead.rs`)**:
   - `Staging` aloca fatias em blocos de 64 MiB de `pool::STAGING` (ou upload buffer dedicado), executa detiling na submissão (`Staging::refresh` → `Staging::detile`), e copia sub-recursos via `CopyTextureRegion` (inline em `record_upload` ou na prelúdio via `PreludeUpload::record`).
   - Para slots bindless processados por `heap_textures`, `texture::unstage(resource)` descarta o buffer de staging logo após registrar o upload (a lista mantém o `Arc<Staging>` até o reset pós-fence).
5. **Residência, eviction e telemetria (`crates/victory-gpu/src/residency.rs`, `crates/victory-gpu/src/host.rs`)**:
   - `resource::room()` compara uso DXGI local com o limite (`room_line`), descontando espaço livre do pool convencional de texturas (`pool::texture_room`) e reservas temporárias para render targets/buffers.
   - `host.rs` emite o bloco consolidado de telemetria a cada 5 segundos.

---

## 2. Gargalos comprovados antes das alterações

A auditoria combinada de código (`03A`) e do log real de execução de 29/11/2026 (`479` frames de gameplay em 1440p no hardware de referência, com política convencional `VICTORY_ADAPTIVE_MEMORY=0`) comprovou cinco gargalos objetivos:

| # | Gargalo comprovado | Evidência medida (janela de 5 s / código) | Causa-raiz |
|---|---|---|---|
| **G1** | Varredura `O(N)` completa da `TextureQueue` sob mutex | **`669 ms`** em `taking the slots due` (**`397 ms`** segurando o mutex em `399` passadas); **`41.181`** aquisições do lock e **`1.118 ms`** de espera total entre threads (**`552 ms`** bloqueando threads de gravação) | `TextureQueue::due_and_census(frame)` iterava todos os `17.555–25.000+` itens do `BTreeMap<u32, Waiting>` a cada passada (~80×/s), mesmo quando a maioria estava futura (`due > frame`) ou retida (`held`). Além disso, `texture_slots_room(frame)` adquiria o lock em todas as passadas mesmo com `held` vazio. |
| **G2** | Contenção por aquisições individuais de lock dentro do loop de `heap_textures` | **`20.700`** aquisições `TELL` em 5 s; **`10.090`** slots `NO_MORE` + **`40.000+`** chamadas a `texture_slot_here` | `draw.rs` chamava `host.texture_slot_mapped(index)` (mutex por slot) apesar de `due_and_census` já ter lido `w.mapped` sob lock; `texture_slot_here` travava `self.away` mesmo vazio; `texture_slot_gone` travava `self.made` mesmo em slots não criados (`made == 0`). |
| **G3** | **97,6%** de trabalho redundante no loop de `heap_textures` | **`49.086`** slots processados para apenas **`1.158`** uploads úteis (**2,4%**); **`30.714`** retidos por falta de sala (`HELD`, **62,6%**), **`10.090`** `NO_MORE` (**20,6%**), **`4.824`** rechecks inalterados (**9,8%**) | Slots não criados (`made == 0`) em `!room` executavam `heap.handle`, leitura de view e `mapped_bytes` antes de serem imediatamente retidos (`Told::Held`); múltiplos slots na mesma passada apontando para a mesma textura repetiam `mapped_bytes`, `unchanged()`, `fingerprint()` e tentativas de upload; escritas obsoletas (`live_write != write`) continuavam sendo processadas até o descarte tardio em `tells.tell`. |
| **G4** | Fragmentação de heaps de tiles, `UpdateTileMappings` sem batch e falha de mapeamento com tiles livres no pool | `tiles::POOL` com **`320 MB`** alocados (**`185 MB`** em uso, **`135 MB`** livres espalhados) e **`0` heaps devolvidos**; **`9.938`** uploads deixaram nível retido sem memória e **`7.981`** uploads foram re-registrados | `tiles::take()` usava *first-fit*, impedindo heaps parcialmente vazios de drenarem até 100% livres; `give_locked` emitia 1 `UpdateTileMappings` por nível mip; sob `!room`, `Tiled::uploaded` recusava mapear níveis retidos mesmo havendo dezenas de MiB em tiles **já livres dentro dos heaps existentes** (custo `0 B` de VRAM DXGI nova), fazendo a GPU descartar cópias e forçando re-uploads completos. |
| **G5** | Staging e transferência de níveis mip não mapeados em texturas `on_demand` | **`23.701 MB`** enviados em ~2,5 min e **`954 MiB`** de staging em `resting` | Para texturas reservadas (`on_demand`) com `first_mip = 0` mas apenas mips menores residentes (ex.: mips `3..12`), `staging()` alocava buffer completo desde o mip `0`, `detile()` preenchia megabytes já zerados com `linear.fill(0)`, e `PreludeUpload::record()` emitia `CopyTextureRegion` para sub-recursos sem tiles mapeados. |

Diferenciação explícita observada na auditoria:
- **Solicitações únicas vs. tentativas repetidas:** a maioria das visitas da fila eram re-visitas (`held`, `later`, `no_more`, `recheck`) sobre o mesmo conjunto de slots, não novas escritas de descritores.
- **Recursos pendentes vs. bloqueados:** slots com `mapped == 0` ou `!room` aguardam elegibilidade sem travar a fila; apenas slots efetivamente sem staging ou sem tiles disponíveis ficam adiados com backoff/intercalação justa.
- **Memória reservada vs. efetivamente mapeada:** `CreateReservedResource` reserva espaço virtual de GPU (`3.588 MB` não alocados no log), enquanto apenas os tiles mapeados em `tiles::POOL` (`185 MB` em `320 MB` de heaps) consomem VRAM física.

---

## 3. Otimizações implementadas na fila e descritores (Subetapa 03B)

Arquivos modificados: [`crates/victory-gpu/src/descriptor/host.rs`](../../crates/victory-gpu/src/descriptor/host.rs), [`crates/victory-gpu/src/draw.rs`](../../crates/victory-gpu/src/draw.rs).

1. **Índice secundário por frame devido (`by_due: BTreeSet<(u64, u32)>`) e censo incremental em `TextureQueue`**:
   - Todas as mutações da fila (`put`, `take_out`, `update_same`) mantêm `by_due` em `O(log N)` e os contadores de censo (`waiting_memory`, `partly`, `recheck`) em `O(1)`.
   - `due_and_census(frame)` e `texture_slots_all_due(frame)` consultam exclusivamente `by_due.range(..=(frame, u32::MAX))` (`O(K_due)` em vez de `O(N_total)`), preservando integralmente a ordenação `Due::ordered_full` e a intercalação justa de retries de staging introduzida na Etapa 02.2.
2. **Eliminação de locks redundantes na fila e no heap**:
   - `KnownSlot { checked, mapped, enqueued_ms }` é capturado junto de `due_and_census` sob o mesmo lock, eliminando chamadas individuais a `host.texture_slot_mapped(index)` no loop de `heap_textures`.
   - `HostHeap::has_held: Arc<AtomicBool>` torna `texture_slots_room(frame)` **O(1) sem lock** quando nenhum slot está retido por falta de sala.
   - `HostHeap::away_count: AtomicUsize` torna `texture_slot_here(index)` **O(1) sem lock** quando o mapa `away` está vazio; `texture_slot_gone(index)` verifica `made == 0` antes de travar `self.made`.
3. **Cancelamento imediato de entradas obsoletas, fast-path `!room` e deduplicação por passada em `draw.rs`**:
   - No início de cada iteração de `heap_textures`, se `QueueMarks` já indicar `live_write != write` (slot sobrescrito ou atendido por leitura de tabela), a entrada obsoleta é cancelada em `O(1)` antes de qualquer leitura de view ou memória.
   - Em `!room`, slots não criados (`host.texture_slot_is_unmade(index) == true`, lock-free) não possuem cópia host para reclamar nem podem ser re-enviados por `reupload_when_full`; são retidos imediatamente (`Told::Held`) sem `mapped_bytes`/leitura de view, preservando integralmente a reclamação `mapped == 0` e o re-upload para slots que possuem cópia host.
   - Caches efêmeros restritos à passada atual (desativados durante `baking`): `mapped_cache` por `(address, len)`, `fp_cache` por `(at, len)` (ignorado também na última verificação de `RECHECK_FRAMES` para garantir leitura ao vivo antes de `Told::Done(None)`) e `pass_uploaded` por `(resource, copy.serial)` apenas para uploads completos (`again.is_none()`) usando o `staged_from(resource)` efetivo (respeitando recorte `on_demand`), mantendo 100% das publicações de descritor no fence correto.
   - Transições não-`hold` (`later`, `partly`, `recheck`, `defer_staging`) limpam imediatamente qualquer entrada residual em `self.held` e sincronizam `has_held`, impedindo despertares prematuros quando `room()` dispara.

---

## 4. Otimizações em recursos reservados, tiles e níveis mip (Subetapa 03C)

Arquivos modificados: [`crates/victory-gpu/src/tiles.rs`](../../crates/victory-gpu/src/tiles.rs).

1. **Alocação *best-fit* de heaps de tiles (`pick_best_fit_heap`) + rastreamento lock-free de tiles livres (`FREE_TILES`)**:
   - Substituição de *first-fit* por *best-fit* (heap existente mais cheio que comporta `count` tiles), concentrando alocações ativas nos mesmos heaps para que heaps menos ocupados drenem até 100% livres e sejam devolvidos à DXGI por `give_back()`.
   - Cache `Heap::free_count` em `O(1)` e atômico global `FREE_TILES` expondo `tiles::free_bytes()` sem lock.
2. **Batching de `UpdateTileMappings` por heap (`give_locked_split`)**:
   - Regiões de múltiplos níveis mip (padrão e empacotados) alocados no mesmo heap de 64 MiB são agrupadas e submetidas em **uma única chamada `UpdateTileMappings`** por heap, reduzindo chamadas de driver e sincronizações `tiles_mapped_on`.
3. **Reaproveitamento de tiles livres com crescimento zero de VRAM sob `!room` (`TileAllocPolicy::ReuseExistingOnly`)**:
   - Quando `room == false`, `Tiled::uploaded` usa `TileAllocPolicy::ReuseExistingOnly`, que permite mapear níveis retidos exclusivamente usando tiles **já livres em heaps previamente criados de `tiles::POOL`**, sem jamais invocar `CreateHeap` (`0 B` de crescimento em VRAM DXGI).
   - O método `uploaded_on(..., room: bool)` mantém semântica estrita (`TileAllocPolicy::Deny` para `false`), preservando 100% dos contratos dos testes existentes.
   - A correção da Etapa 01 (`!reserved` em `use_texture_pool`) foi integralmente preservada.

---

## 5. Otimizações em transferências, staging e sincronização (Subetapa 03D)

Arquivos modificados: [`crates/victory-gpu/src/texture.rs`](../../crates/victory-gpu/src/texture.rs).

1. **Recorte de staging one-shot para o maior mip residente em texturas `on_demand` (`staging()`)**:
   - Em uploads one-shot da passada bindless (`on_demand && PICKING && !BAKING && level0 == 0 && slices == 1`), `staging()` consulta `held_levels_for()` antes da alocação e eleva `first` para o mip residente mais detalhado (`top_held = held.trailing_zeros()`), evitando alocar, ler, hashear, zerar e copiar mips superiores ausentes. `Staging::requested_read` preserva o tamanho original pedido para que `staged(resource, ask = true)` retorne `whole == false` quando houve recorte, garantindo fallback de re-verificação para objetos `View::Shader`.
   - `Staging::detile()` aplica a máscara `cover = u32::MAX << self.first` sobre `self.detiled`, garantindo que `on_demand.uploaded()` jamais mapeie tiles para níveis `< self.first` não cobertos pelo buffer de staging atual. Quando mips maiores chegam depois, o acompanhamento `partly` / `remapped` dispara novo upload com `first` menor.
2. **Eliminação de zero-fills redundantes em memória write-combined (`Staging::written_mips`)**:
   - Como buffers de staging recém-criados ou reutilizados de `pool::STAGING` já chegam zerados, `Staging::detile()` só executa `linear.fill(0)` para um nível não retido caso `written_mips` indique que aquele mip já havia recebido dados não nulos naquele mesmo buffer.
3. **Omissão de `CopyTextureRegion` para sub-recursos sem tiles em `PreludeUpload::record()`**:
   - Como `PreludeUpload::finish_refresh()` já mapeou os tiles antes de gravar o prelúdio, `PreludeUpload::record()` consulta `Tiled::backed_mask()` (uma única leitura sob lock) e ignora `CopyTextureRegion` para sub-recursos sem tiles (que o hardware D3D12 descartaria de qualquer forma), economizando banda PCIe e comandos de cópia.

---

## 6. Garantias de coerência, sincronização e integridade visual

- **Coerência de descritores e fences:** toda entrada deduplicada em `pass_uploaded` continua executando exatamente o caminho de publicação correspondente (`sync.publish`, `texture_slot_show_ahead`, `texture_slot_flip` ou `texture_slot_show_after`), nunca publicando descritores antes do fence do upload.
- **Invariante de tiles e mips:** nenhum tile ou recurso referenciado pela GPU é desmapeado ou liberado antecipadamente; a devolução de tiles ocorre exclusivamente no `Drop` de `Tiled` (após `retire`/reset das listas). A máscara `cover` em `Staging::detile` impede mapear tiles para mips não copiados.
- **Alinhamento, footprints e barreiras:** todos os `GetCopyableFootprints`, offsets de 512 bytes, `RowPitch` de 256 bytes, barreiras de aliasing/transição e sincronizações de fila (`tiles_mapped_on`, `execute_sync_internal`) permanecem intactos.
- **Nenhuma redução artificial de qualidade:** nenhum nível mip residente é descartado ou degradado; a otimização apenas evita copiar/alocar níveis ausentes ou redundantes.

---

## 7. Telemetria implementada, semântica e unidades (Subetapa 03E)

Emitida em uma única linha agregada a cada **5 segundos** no `Meter` de [`crates/victory-gpu/src/host.rs`](../../crates/victory-gpu/src/host.rs) (`streaming telemetry (5s): ...`), usando apenas contadores atômicos e um ring buffer lock-free fixo de 256 amostras (`LatencyRing`), sem logs por frame nem por recurso:

| Grupo | Campos | Semântica e unidade |
|---|---|---|
| **Fila (`STREAM_QUEUE_STATS`, janela 5 s)** | `unique`, `coalesced`, `cancelled (overwrite, removed, stale_pass)`, `retries`, `pending_age avg/max` | Contagem de solicitações únicas enfileiradas, coalescidas (`seen`), canceladas (sobrescritas na fila, removidas por tabela/limpeza, ou saltadas como obsoletas na passada), transições de retry (`later`/`hold`/`defer_staging`) e idade média/máxima dos slots devidos não-recheck (**ms**). |
| **Latência de admissão na fila (`ADMISSION_LATENCY`, janela 5 s)** | `queue_admit`: `served`, `avg`, `p50`, `p95`, `p99`, `max` | Tempo desde o enfileiramento (`enqueued_ms`) até o primeiro atendimento/registro pela passada de CPU (`note_served`, **ms**). |
| **Conclusão de upload GPU (`UPLOAD_COMPLETE_LATENCY`, janela 5 s)** | `upload_done`: `gpu`, `avg`, `p50`, `p95`, `p99`, `max` | Tempo desde o pedido de upload (`asked_ms`) até a conclusão do fence GPU (`ahead::Job::then` ou `texture_slots_flip` com `after <= finished`, **ms**). |
| **Disponibilidade efetiva (`READY_LATENCY`, janela 5 s)** | `ready`: `pub`, `avg`, `p50`, `p95`, `p99`, `max` | Tempo total desde o enfileiramento (`enqueued_ms`) até a publicação efetiva do descritor no heap shader-visible após o fence GPU (`texture_slots_flip`, **ms**). |
| **Otimizações de passada (`STREAM_PASS_STATS`, janela 5 s)** | `dedup_uploads`, `fast_held_unmade`, `mapped_cache_hits`, `fp_cache_hits`, `mapped_locks_saved` | Uploads deduplicados por recurso na mesma passada, slots não criados retidos em fast-path sob `!room`, acertos de cache de `mapped_bytes` e `fingerprint`, e locks de `texture_slot_mapped` evitados via `KnownSlot`. |
| **Motivos de adiamento (janela 5 s)** | `away`, `no_more`, `room_held`, `time_cap`, `byte_cap` | Slots adiados por memória ausente, sem progresso parcial, falta de sala em VRAM, limite de tempo ou limite de bytes da passada. |
| **Transferências evitadas (`TRANSFER_OPT_STATS`, acumulado)** | `trimmed_stagings (KiB)`, `unmapped_copies_skipped (KiB)`, `zero_fills_skipped (KiB)` | Contagem e volume (**KiB**) economizados por recorte de staging `on_demand`, cópias de prelúdio ignoradas em tiles não mapeados e zero-fills evitados em `detile()`. |
| **Tiles (`TILE_OPT_STATS` / `tiles::STATS`, acumulado / instantâneo)** | `regions`, `batched_calls_saved`, `full_card_pool_reuses (KiB)`, `pool_free (MiB)`, `heaps_returned` | Regiões mapeadas, chamadas `UpdateTileMappings` evitadas por batching, alocações reaproveitadas sob `!room` (**KiB** com 0 B de VRAM nova), tiles livres no pool (**MiB**) e heaps de 64 MiB devolvidos à DXGI. |
| **Contenção de locks (`QUEUE_LOCK`, janela 5 s)** | Existente + `not_taken` | Mantida na linha `the texture queue's lock in the last 5 seconds`, agora também contabilizando `texture_slots_room` evitados lock-free. |

---

## 8. Testes sintéticos e benchmarks D3D12 realizados (Subetapa 03F)

Todos os testes são 100% independentes, reproduzíveis e livres de assets proprietários:

| Cenário (Seção 10) | Cobertura implementada | Localização |
|---|---|---|
| 1. Streaming contínuo multi-textura | 200 frames contínuos de criação, mapeamento, upload e rotação em ring de texturas reservadas na RTX 3050 | `tiles::tests::stage03_d3d12_streaming_benchmark` |
| 2. Solicitações duplicadas | Coalescência (`seen = true`), deduplicação por recurso em `heap_textures` e caches de passada | `descriptor::host::stage03_queue_tests::large_queue_25k_slots_fast_paths_and_cancellation` |
| 3. Invalidação e substituição | Sobrescrita de slot (`written` / `changed`) + substituição completa de conteúdo RGBA8 em GPU com readback pixel-a-pixel | `tiles::tests::batched_tile_mappings_and_reuse_existing_only_on_gpu` |
| 4. Residência parcial e chegada incremental de mips | Mips `2..9` mapeados primeiro (mips `0..1` leem `0`), depois promoção de `0..1` via `ReuseExistingOnly`, verificado por readback; mais `levels_on_demand_on_the_card` em WARP (`BC7`/`BC3`/LOD 0 e 3) | `tiles::tests::batched_tile_mappings_and_reuse_existing_only_on_gpu`, `tiles::tests::levels_on_demand_on_the_card` |
| 5. Pressão fixa e variável de memória | Alternância `room = true/false` a cada 25 frames + execução completa sob `VICTORY_ADAPTIVE_MEMORY=0` e `VICTORY_ADAPTIVE_MEMORY=1` | `tiles::tests::stage03_d3d12_streaming_benchmark` |
| 6. Filas com milhares de pendentes | Equivalência randomizada (2.000 transições) + fila de **25.000 slots** (`250` devidos, `400` passadas) single-thread e multi-thread (4 escritores + 1 leitor) | `descriptor::host::stage03_queue_tests::*` |
| 7. Fragmentação de pool/heaps | Simulação comparativa *first-fit* vs. *best-fit* demonstrando drenagem e devolução de heap à DXGI | `tiles::tests::best_fit_heap_packing_drains_fragmented_heaps` |
| 8. Fences atrasados / justiça de staging | Preservação da intercalação justa (`staging_retries_rotate_and_a_rewritten_slot_loses_its_claim`) e lista síncrona/reset seguro sob fences | `descriptor::host::tests::staging_retries_*` + suíte `pool`/`residency` |
| 9. Cancelamento de solicitações obsoletas | Cancelamento por sobrescrita, remoção (`remove`) e detecção lock-free via `QueueMarks` | `descriptor::host::stage03_queue_tests::large_queue_25k_slots_fast_paths_and_cancellation` |
| 10. Integridade por readback GPU | `CopyTextureRegion` textura → readback buffer em RTX 3050 conferindo cada sub-recurso | `tiles::tests::batched_tile_mappings_and_reuse_existing_only_on_gpu` |
| 11. Comparação com padrão procedural próprio | Gerador determinístico RGBA8 por `(mip, x, y, seed)` verificado byte a byte (`0` pixels divergentes em todos os 10 mips) | `tiles::tests::batched_tile_mappings_and_reuse_existing_only_on_gpu` |
| 12. Estabilidade prolongada / crescimento de memória | 200 frames contínuos com monitoramento DXGI `CurrentUsage` (`start` / `peak` / `end`) e verificação de pré-condições de RAM/VRAM | `tiles::tests::stage03_d3d12_streaming_benchmark` |

Pré-condições de segurança verificadas antes dos benchmarks D3D12 (29/11/2026): `RAM_FREE = 10.864 MiB`, `COMMIT_FREE = 12.566 MiB`, `RTX 3050 VRAM usada = 0 / 6144 MiB`, `GPU util = 0%`.

---

## 9. Resultados comparativos (antes vs. depois)

Medições executadas em perfil `--release` na máquina de referência (i5-13420H + RTX 3050 6 GB, driver `621.40`):

### 9.1 Fila `TextureQueue` e contenção de locks (25.000 slots, 250 devidos, 400 passadas)

| Métrica | Baseline (antes da Etapa 03) | Etapa 03 (`ADAPTIVE=0`) | Ganho (`ADAPTIVE=0`) | Etapa 03 (`ADAPTIVE=1`) | Ganho (`ADAPTIVE=1`) |
|---|---:|---:|---:|---:|---:|
| Varredura da fila (`400` passadas, 1 thread) | `24.871 µs` | **`1.495 µs`** | **`16,64×`** (**`-94,0%`**) | **`1.415 µs`** | **`17,20×`** (**`-94,2%`**) |
| Tempo da passada sob contenção (4 escritores + 1 leitor) | `32.231 µs` | **`3.591 µs`** | **`8,98×`** (**`-88,9%`**) | **`5.764 µs`** | **`4,86×`** (**`-79,4%`**) |
| Espera total de lock das threads escritoras | `126.463 µs` | **`12.215 µs`** | **`-90,3%`** | **`18.964 µs`** | **`-83,0%`** |

### 9.2 Recursos reservados, tiles e staging na RTX 3050 (`--release`)

| Métrica D3D12 (RTX 3050) | Baseline | Etapa 03 (`ADAPTIVE=0`) | Etapa 03 (`ADAPTIVE=1`) |
|---|---:|---:|---:|
| `UpdateTileMappings` (64 texturas 1024×1024 RGBA8, 11 mips) | `320` chamadas (`55.775 µs`) | **`78` chamadas (`30.809 µs`)** — **`-75,6%`** chamadas, **`1,81×`** mais rápido | **`78` chamadas (`31.489 µs`)** — **`-75,6%`** chamadas, **`1,87×`** mais rápido |
| Promoção de mips sob `!room` com tiles livres no pool (16 texturas) | `0/16` (`100%` adiadas / re-upload) | **`16/16`** (`32` alocações, **`20.480 KiB`**, **`0 B`** de crescimento de heap) | **`16/16`** (`32` alocações, **`20.480 KiB`**, **`0 B`** de crescimento de heap) |
| Staging one-shot `on_demand` (1024×1024 RGBA8, mips `3..10` residentes) | `5.471 KiB` | **`95 KiB`** (**`-98,3%`** bytes de staging/upload evitados) | **`95 KiB`** (**`-98,3%`**) |
| Streaming contínuo 200 frames — frame time P50 / P95 / P99 | — | **`0,563 ms` / `0,667 ms` / `6,449 ms`** | **`0,565 ms` / `0,665 ms` / `4,595 ms`** |
| VRAM DXGI em 200 frames (`start` / `peak` / `end`, budget `5233 MiB`) | — | **`11` / `75` / `75 MiB`** (1 heap de 64 MiB retido conforme projeto, crescimento limitado) | **`11` / `75` / `75 MiB`** (idêntico e limitado) |

### 9.3 Comparação com as metas experimentais (Seção 11)

- **Redução >= 30% de trabalho redundante na fila:** atingida em carga sintética (**`-94,0%`** na varredura de 25k slots; eliminação de locks por slot e fast-path `!room`).
- **Redução >= 25% de bytes comprovadamente redundantes em uploads:** atingida para uploads parciais `on_demand` (**`-98,3%`** em 1024×1024 com mips `3..10` residentes) e eliminação de cópias de prelúdio em tiles não mapeados.
- **Redução de contenção de locks:** atingida (**`-83,0%`** a **`-90,3%`** de espera em escritores concorrentes).
- **Zero starvation reprodutível / zero corrupção visual / crescimento de memória limitado:** comprovados nos testes sintéticos e D3D12.
- **Latência P95/P99 e frame times em cena interativa real:** melhoria sintética comprovada; validação em cena interativa real permanece pendente (Seção 13).

---

## 10. Validação da suíte obrigatória e rastreabilidade do binário release

Todos os comandos obrigatórios foram executados com sucesso após o último ajuste:

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | **OK** (`0` erros, `0` avisos) |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | **OK** — **`484` passed**, `0` failed, `41` ignored (+11 novos testes de unidade/concorrência/GPU, incluindo `BC7` comprimido, slices reutilizados com bytes residuais não nulos e concorrência multi-thread) |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | **OK** — **`537` passed**, `0` failed, `41` ignored |
| `cargo test --workspace -- --test-threads=1` | **OK** (`1.151` na bateria completa da Etapa 03 + revalidação de `victory-gpu` com `484`/`537` após os 5 novos testes de regressão direcionados) |
| `cargo clippy -p victory-gpu --all-targets` | **OK** — **`0` avisos nos arquivos modificados** (permanece apenas 1 aviso pré-existente em `shadow.rs:1777` não tocado) |
| `cargo xtask policy` | **OK** (`asset policy: 304 files ok` — revalidado após esta revisão) |
| `cargo build --release -p victory` | **OK** (`target/release/victory.exe` gerado com sucesso) |
| `tiles::tests::levels_on_demand_on_the_card` (WARP) | **OK** (`15` chamadas `UpdateTileMappings`, todos os 7 cenários + amostragem LOD 0 e 3 aprovados) |

**Binário release local (não versionado):**
- Caminho: `target/release/victory.exe`
- SHA-256: `F86007D72D35CEA8BE2B46A8E5D9B864AB05EE3E1FBE5BB9F4161BF12D075257`

---

## 11. Impacto na latência de admissão, contenção de locks e uso de memória

- **Contenção de locks:** a eliminação da varredura `O(N)` em `due_and_census` reduziu em **90,3%** o tempo de espera das threads de gravação sob carga concorrente (4 escritores + 1 leitor sobre 25.000 slots), atacando diretamente o gargalo de `1.118 ms` / 5 s observado no log real.
- **Latência de admissão:** o recorte de staging one-shot (`-98,3%` bytes em texturas 1024×1024 parcialmente mapeadas) evita que poucas texturas parcialmente residentes esgotem o orçamento `SPENT` do frame, permitindo admitir muito mais texturas por frame; o `LatencyRing` agora mede P50/P95/P99 reais em produção.
- **Uso de memória:** `TileAllocPolicy::ReuseExistingOnly` aproveita tiles já livres em `tiles::POOL` sob `!room` com `0 B` de crescimento em VRAM, enquanto *best-fit* concentra tiles ativos para permitir devolução de heaps de 64 MiB à DXGI.

---

## 12. Verificação de integridade gráfica por readback e comparação de referência

- `tiles::tests::batched_tile_mappings_and_reuse_existing_only_on_gpu` executou na **RTX 3050** com padrão RGBA8 procedural determinístico em textura reservada `512×512` (`10` mips):
  - **Passo 1 (residência parcial + batching):** mips `2..9` mapeados em lote e validados pixel a pixel contra a referência (`0` divergências); mips `0..1` não mapeados retornaram exatamente `[0, 0, 0, 0]`.
  - **Passo 2 (promoção sob `!room`):** mips `0..1` promovidos via `ReuseExistingOnly` sem novo heap (`0 B` de crescimento).
  - **Passo 3 (invalidação/substituição):** re-upload completo com novo seed (`seed = 2`) validado pixel a pixel nos 10 mips (`0` pixels obsoletos ou corrompidos).
- `tiles::tests::compressed_bc7_partial_residency_incremental_reuse_and_pending_transfers_on_gpu` validou na **RTX 3050** formato comprimido **`DXGI_FORMAT_BC7_UNORM`** (`1024×1024`, `11` mips): residência parcial (`3..10`), promoção incremental sob `!room` via `ReuseExistingOnly` (`1..2`, **`0 B`** de crescimento de heaps), promoção final do mip `0` e duas listas de comandos pendentes enfileiradas em sequência (`ExecuteCommandLists(&[l3, l4])`), conferindo cada byte de todos os 11 mips por readback GPU com `0` divergências.
- `pool::tests::reused_staging_slice_clears_nonzero_residual_bytes_with_partial_overlap` validou reutilização de fatias de `pool::STAGING` preenchidas com bytes residuais não nulos (`0xA5`/`0x5A`), tamanho não alinhado a 512 bytes e sobreposição parcial (`start < used_to`), comprovando zeramento integral antes do detiling.
- `tiles::tests::levels_on_demand_on_the_card` validou `BC7`, `BC3`, mapeamentos multi-range e amostragem por compute shader com `ResourceMinLODClamp` (`0.0` e `3.0`).

---

## 13. Validações práticas pendentes

1. **Execução interativa real em cena pesada (paired A/B com `target/release/victory.exe`)** comparando o log de 5 s da Etapa 02.2 vs. Etapa 03 para medir em produção:
   - Queda real de `taking the slots due` e `the texture queue's lock` (meta: validar redução próxima à obtida no benchmark sintético).
   - Queda real de `9.938` uploads com nível retido sem tiles e `7.981` re-uploads.
   - Queda real do volume total de upload (`23.701 MB`) e de staging em `resting` (`954 MiB`).
   - Percentis P50/P95/P99 de admissão (`streaming telemetry (5s)`) e FPS/frame times reais em cena.
2. **Validação em sessão longa (> 30 minutos)** confirmando estabilidade térmica, ausência de leaks e retorno efetivo de heaps de tiles (`heaps_returned > 0`) em transições de área.
3. **Execução de `levels_on_demand_on_the_card` com D3D12 Debug Layer na RTX 3050** (no ambiente atual o recurso opcional do Windows *Graphics Tools* não está instalado; o teste foi validado na GPU real sem debug layer via `batched_tile_mappings_and_reuse_existing_only_on_gpu` e no adaptador WARP via `levels_on_demand_on_the_card`).

---

## 14. Limitações conhecidas e riscos residuais

- **Escopo preservado fora da Etapa 04:** a contenção do lock global de submissão (`victory-submit`) e refreshes de buffers sem cópia pertencem à Etapa 04 e não foram alterados aqui.
- **Mips desmapeados posteriormente em texturas `Tiled` vivas:** `tiles::Tiled` ainda não desmapeia dinamicamente mips superiores individuais enquanto a textura continua viva (somente na destruição/eviction segura via `Drop` pós-fence), pois desmapeamento em tempo de vida exigiria sincronização explícita de fence por sub-recurso e reescrita coordenada de descritores para evitar leituras concorrentes de shaders.
- **D3D12 Debug Layer opcional ausente no host:** instalar *Graphics Tools* no Windows permitirá executar também a verificação com debug layer ativa na RTX 3050.
- **Overhead de `by_due`:** cada atualização de `due` na `TextureQueue` custa `O(log N)` em `BTreeSet` (centenas de nanossegundos), largamente compensado pela redução de `16,6×–17,2×` na varredura de `due_and_census` e redução de `83%–90%` na espera de locks concorrentes.

---

## 15. Recomendações para a Etapa 04

1. **Coletar primeiro um log interativo de 5–10 minutos** com o novo `target/release/victory.exe` (`VICTORY_ADAPTIVE_MEMORY=0` padrão) para confirmar em cena real os ganhos da nova linha `streaming telemetry (5s)`.
2. **Atacar na Etapa 04 o gargalo de CPU em `victory-submit`**: refreshes redundantes de buffers/texturas sem cópia, contenção do lock de submissão e sobreposição CPU/GPU na preparação de listas.
3. **Avaliar desmapeamento seguro de mips ociosos** somente se os logs reais pós-Etapa 03 ainda mostrarem pressão de VRAM significativa em `tiles::POOL` após o empacotamento *best-fit* e o reaproveitamento `ReuseExistingOnly`.
