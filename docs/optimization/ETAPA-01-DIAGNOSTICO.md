# ETAPA 01 — Diagnóstico, Instrumentação e Estabilização do VIctory-NVIDIA

**Branch local:** `feat/low-spec-diagnostics` (baseada em `main` @ `63b902f`)  
**Data da análise:** 2026-11-28  
**Escopo:** Auditoria integral dos 4 logs locais e relatórios de crash, mapeamento da arquitetura de renderização e gerenciamento de VRAM/RAM, correções mínimas sustentadas por evidências, telemetria leve de memória/fragmentação e protocolo A/B reproduzível.

> [!IMPORTANT]
> **Resumo executivo da Etapa 01:** A investigação confirmou **dois defeitos concretos no código da camada de compatibilidade** que explicam diretamente a renderização incompleta (texturas ausentes / modelos simplificados), a explosão de fragmentação no texture pool (`869 MiB` livres porém não recuperáveis pelo DXGI), os avisos repetidos de reenvio com `first_level=3` e o estresse de RAM/VRAM que precedeu os crashes das Runs 2 e 4:
> 1. **Bug crítico (`resource.rs`)**: `host_texture_as(..., reserved=true)` não ignorava o texture pool quando `VICTORY_TEXTURE_POOL=1` e `VICTORY_LEVELS_ON_DEMAND=1` estavam ativos simultaneamente. Todas as texturas elegíveis a streaming sob demanda (`CreateReservedResource`) eram redirecionadas ao `pool::texture` (alocação cheia de todos os mips), rejeitadas por `tiles::Tiled::make` (`GetResourceTiling` retornava 0 tiles), descartadas imediatamente para `resting` (2,5 s) e **realocadas pela segunda vez** em tamanho completo — criando blocos de 64 MiB em padrão tabuleiro de xadrez (~50% mortos), anulando `tiles` (`0` texturas tiled em vez de `3.773 MiB` economizados) e anulando `held_only()`.
> 2. **Bug de falsos reenvios (`draw.rs` + `descriptor/host.rs`)**: Com `held_only() == false` (quando `VICTORY_LEVELS_ON_DEMAND=1`), o recheck pós-upload de texturas com `first_level > 0` (95% dos avisos na Run 4, majoritariamente `first_level=3`) calculava o fingerprint sobre toda a cadeia desde o mip 0 (`staged_memory`), invadindo a memória de texturas vizinhas empacotadas a 16 KiB de distância; adicionalmente, transições para `partly`/`later` não limpavam `w.checked`, mantendo o fingerprint obsoleto ativo em passes futuros.
> 3. **Causa dos crashes/congelamentos**: Na **Run 2**, exaustão de VRAM (`6.511 MiB` usados sobre orçamento de `5.226 MiB`) + queda de commit gerou 6 falhas simultâneas de `E_OUTOFMEMORY` (`0x8007000E`) em `ID3D12GraphicsCommandList::Close`. Na **Run 4**, após o texture pool bloquear `19.518/23.906` slots e o sistema atingir **97% da RAM física (`440 MiB` livres)** e **96,5% do commit expandido (`27,22 GiB`, `970 MiB` livres)** com esperas de `MakeResident` até `388,0 ms`, o pipeline de renderização congelou por **29–30,5 s** (enquanto o timer de `xmem` continuou disparando com `0` leituras), terminando em exceção `0xc0000005` (escrita em `0x0`) no executável do título.

---

## 1. Diagnóstico Técnico Completo

### 1.1 Hardware e ambiente verificados nos logs

| Componente | Especificação verificada | Fonte nos logs / sistema |
|---|---|---|
| Equipamento / SO | Acer Nitro V15 (`ANV15-51`), Windows 11 Pro (`10.0.26300`), D3D12 SM 6.8 (`C:\WINDOWS\SYSTEM32\D3D12Core.dll`) | Run 4 `L4`, `L63` |
| CPU | Intel Core i5-13420H — 4 P-cores + 4 E-cores (8 físicos / 12 lógicos); `cores.rs` identifica `fast=8 of=12` | Run 4 `L67` |
| GPU dedicada | NVIDIA GeForce RTX 3050 6GB Laptop (`own_memory_mb=6001`); orçamento local DXGI `5.233 MiB` inicial → `5.136–5.139 MiB` em gameplay; memória compartilhada `7.385 MiB` | Run 4 `L5`, `L177`, `L12418` |
| Driver NVIDIA | `617.14.0` (Runs 1 e 2) → `621.40.0` (Runs 3 e 4); Streamline SDK `2.14.16`, NGX `310.9.16`, DLSS-G desativado (não suportado na RTX 3050) | Runs 1–4 `L3–L5`, `L64` |
| RAM física e Commit | `16.473.976 KiB` (`15,71 GiB` utilizáveis); commit total expandido pelo Windows até `28.546.172 KiB` (`27,22 GiB`) no crash da Run 4 | Run 4 `L12636–L12641` |
| Perfil do título | Xbox Series S (`Lockhart`, `930.048.020-vb_sub_story`); `720p → 1080p` DLSS Quality (Runs 1–2) e `540p → 1080p` DLSS Performance (Runs 3–4); Frame Generation desligado | Runs 1–4 `L1`, `crash.log` |

### 1.2 Memória de Vídeo (VRAM): auditoria dos mecanismos e dos `869 MiB` livres no pool

#### Descoberta central — Conflito `VICTORY_TEXTURE_POOL=1` × `VICTORY_LEVELS_ON_DEMAND=1`

A análise do código em [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L1324-L1334), [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L1736-L1775) e [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L3025-L3060) revelou uma interação destrutiva não documentada:

1. Quando `VICTORY_LEVELS_ON_DEMAND=1`, `resource::held_only()` retorna `false` (`!crate::tiles::wanted()`), desativando propositalmente o recorte de mipmaps não residentes porque `tiles::Tiled` deveria alocar o recurso com `CreateReservedResource` (sem VRAM inicial) e mapear apenas os tiles dos níveis efetivamente carregados via `UpdateTileMappings`.
2. Em `hosted()`, para texturas 2D de 1 layer, com múltiplos mips, tamanho `>= VICTORY_LEVELS_MIN_KB` e memória parcialmente mapeada, o código chama `host_texture_as(..., reserved = true)`.
3. **Defeito encontrado:** `host_texture_as()` verificava `crate::pool::texture_on()` **antes** de verificar `reserved`! Assim, quando `VICTORY_TEXTURE_POOL=1` (Runs 1, 2 e 4), `pool::texture()` interceptava a chamada e criava um `CreatePlacedResource` **convencional de cadeia inteira** dentro de um bloco de 64 MiB do texture pool.
4. De volta a `hosted()`, `tiles::Tiled::make()` consultava `GetResourceTiling` nesse recurso placed; como não era um `ReservedResource`, o D3D12 retornava `total == 0` tiles, fazendo `Tiled::make()` retornar `None`.
5. O recurso pooled recém-criado era **imediatamente descartado** (`drop`), liberando seu trecho para `pool::resting` (inutilizável por `REST = 2.500 ms` até a GPU drenar). Logo em seguida, o fallback chamava `host_texture()` — que alocava a **mesma textura em tamanho completo pela segunda vez** em outro trecho do pool!

**Prova direta nos 4 logs:**
- **Run 3 (`VICTORY_TEXTURE_POOL=0`, `VICTORY_LEVELS_ON_DEMAND=1`):** `victory_gpu::tiles` funcionou perfeitamente — pico de `4.152` texturas tiled vivas (`7.398` criadas), consumindo apenas **`54–58 MiB`** de VRAM mapeada contra **`3.831–4.831 MiB`** de tamanho total (**`3.773–4.777 MiB` de VRAM economizados**!).
- **Runs 1, 2 e 4 (`VICTORY_TEXTURE_POOL=1`, `VICTORY_LEVELS_ON_DEMAND=1`):** **ZERO** linhas de `victory_gpu::tiles` após o banner inicial (`STATS[4] == 0`), **ZERO** recorte `held_only()`, e explosão súbita de `free in texture blocks` durante o carregamento inicial **antes** de qualquer eviction:
  - Run 2: `17 MiB` (`12:55:30`) → **`1.070 MiB`** (`12:55:36`, em apenas 6 s!).
  - Run 4: `86 MiB` (`13:28:02`) → **`875 MiB`** (`13:28:07`, em apenas 5 s!), permanecendo em **`869 MiB`** até o congelamento!

#### Diagnóstico exato dos `869 MiB` livres internamente no texture pool (Seção 7.1)

Os `869 MiB` reportados em `the texture queue's room: 4611 MB in use - 869 MB free in texture blocks` (Run 4 `L12418`) **não representam desperdício 100% inútil, nem memória 100% reutilizável**:

- **Natureza da fragmentação:** Como cada textura sob demanda alocava o trecho A (descartado imediatamente → `resting` 2,5 s → depois `free`) e o trecho B (mantido vivo), os blocos de 64 MiB ficaram em padrão **tabuleiro de xadrez (~50% ocupados / ~50% livres)**.
- **Fragmentação externa (para DXGI / sistema / render targets / buffers):** **100% comprometida.** Em [pool.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/pool.rs#L652-L674), `Pool::shrink()` só devolve ao D3D12 blocos **completamente vazios** (`live == 0 && resting == 0`). Um único recurso vivo de 64 KiB impede a liberação de um heap de 64 MiB inteiro. Portanto, os `869 MiB` continuam sendo contabilizados pelo WDDM/DXGI no `CurrentUsage` (`4.611 MiB`), pressionando o orçamento físico de 6 GiB e podendo causar migração de recursos para memória compartilhada (RAM).
- **Reutilização interna (para novas texturas do pool):** Somente trechos que já saíram de `resting` (`> 2,5 s`) **e** cujo buraco contíguo seja maior ou igual ao alinhamento e tamanho da nova textura podem ser reusados pelo `best-fit` em `pool.rs`. Além disso, na Run 4, `room()` só subtrai `pool::texture_room()` (blocos com trechos livres + `resting` não incluído), mas devido ao dobro de alocação sem `tiles` + reserva de targets, a soma pesada (`4.411 MiB`) excedeu a linha de corte (`4.008 MiB` = 78% de `5.139 MiB`) já em `13:28:07` — **14 segundos antes da entrada em gameplay** — bloqueando `19.518` de `23.906` slots processados em 5 s (`81,6%` bloqueados!). Mesmo havendo buracos internos livres no pool, **nenhuma nova textura era admitida para preenchê-los**.
- Para quantificar essa divisão em execuções futuras sem overhead, adicionamos em `pool.rs` e `host.rs` a telemetria periódica `pool state` que separa explicitamente `held`, `free now` (`ranges`, `largest KiB`, `wide >= 1 MiB`), `resting` e `empty`.

#### Auditoria das 10 variáveis de memória exigidas (comportamento real no código vs `victory play`)

> [!NOTE]
> **Descoberta importante de configuração:** O binário `victory play` ([apps/victory/src/play.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/apps/victory/src/play.rs#L55-L116)) limpa todas as variáveis `VICTORY_*` exceto `KEPT`, injeta sua tabela fixa `SETTINGS` (que liga `VICTORY_SLOT_EVICT=1`, `VICTORY_ALLOCATOR_TRIM=1`, `VICTORY_BUDGET_PACK=1`, `VICTORY_TEXTURE_POOL=1`, `VICTORY_RIPE_BLOCKS=0`, `VICTORY_POOL_SMALL=0`, etc.) e só então aplica os `--set` da linha de comando. Por isso, **defaults da crate `victory-gpu` diferem dos valores efetivos executados via `victory play`**.

| Variável | Localização no código | Default na crate | Valor via `victory play` (`SETTINGS`) | Valores nos logs (R1 / R2 / R3 / R4) | Comportamento real verificado |
|---|---|---|---|---|---|
| `VICTORY_TEXTURE_POOL` | [pool.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/pool.rs#L88-L92) | `0` (off) | `1` | `1 / 1 / 0 / 1` | Sub-aloca texturas placed (`<= 16 MiB`, exceto `< 64 KiB` se `VICTORY_POOL_SMALL=0`) em heaps de `64 MiB` (`REST=2500 ms`). Antes do fix da Etapa 01, sequestrava `reserved=true` quebrando `LEVELS_ON_DEMAND`. Sem ele (Run 3), `MakeResident` subiu para `72.000` chamadas / `28,05 s`. |
| `VICTORY_TEXTURE_ROOM_PERCENT` | [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L2025-L2055) | `90%` (clamp `50..=95`) | não definido (`90%`) | `90 / 90 / 70 / 78` | Define a linha de corte (`budget * pct / 100`) em `room()` para admitir novas texturas bindless (`picked by index`). Fórmula: `used - free_in_tex_blocks + buf_reserve + target_reserve < line`. Texturas já existentes na GPU continuam sendo atualizadas (`already on the card is brought up to date`). |
| `VICTORY_CARD_ROOM_FOR_TARGETS_MB` | [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L1898-L1940) | `1280 MiB` (`0` desliga) | não definido (`1280`) | `1280 / 1280 / 1792 / 1600` | Reserva `cap - live_targets` na fórmula de `room()`. Só se libera automaticamente (`settled`) após `live_targets >= 800 MiB` **e** 20 s sem crescer `>= 64 MiB`. Na Run 4, targets cresceram de `847 MiB` (`13:28:27`) para `932 MiB` (`13:28:33`, `+85 MiB`), reiniciando o timer e mantendo `668 MiB` reservados contra novas texturas! |
| `VICTORY_CARD_BUFFERS_MB` | [shadow.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/shadow.rs#L211-L240) | `18%` do budget (`941 MiB` na RTX 3050) | não definido (`941`) | `941 / 941 / 256 / 768` | Teto de VRAM para cópias de buffers modificados por shaders (`DEFAULT` heap + compute compare na GPU). Na Run 3 (`256 MiB`), forçou `399–489 MiB/frame` de comparações na CPU (`25–30 ms` snapshots + `40–86 ms` landing). Na Run 4 (`768 MiB`), reduziu para `86–93 MiB/frame`. |
| `VICTORY_MEMORY_CARD_MB` | [shadow.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/shadow.rs#L5695-L5708) | `768 MiB` (`0` desliga) | não definido (`768`) | `768 / 768 / 512 / 768` | Reserva `cap - card_buffers_live` em `room()` para que texturas não consumam antes da hora o espaço necessário às cópias de buffers na GPU (`card copies of title buffers`). Quando `card_buffers_live` alcança o teto (ex.: `846 MiB` na Run 4 `L12426`), a reserva zera (`1 MiB`). |
| `VICTORY_LEVELS_ON_DEMAND` | [tiles.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/tiles.rs#L78-L106) | `0` (off) | `0` | `1 / 1 / 1 / 1` (via `--set`) | Requer Tiled Resources Tier >= 2 (RTX 3050 = Tier 4). Desativa `held_only()` e cria texturas parcialmente mapeadas como `CreateReservedResource` com heaps de tiles de 64 MiB. Quebrada quando combinada a `TEXTURE_POOL=1` antes do fix da Etapa 01. |
| `VICTORY_LEVELS_MIN_KB` | [tiles.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/tiles.rs#L108-L121) | `1024 KiB` (mín. `64 KiB`) | não definido (`1024`) | `1024 / 1024 / 256 / 256` | Tamanho mínimo da textura (cadeia inteira) para usar `CreateReservedResource`. Abaixar para `256 KiB` amplia o número de texturas elegíveis (Run 3: `7.398` criadas), porém aumenta chamadas de `UpdateTileMappings` (`2.052` chamadas em `105,4 ms` acumulados na Run 3 — custo muito baixo). |
| `VICTORY_SLOT_EVICT` | [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L2427-L2490) | `0` (off) | `1` | `1 / 1 / 1 / 1` | Evicção de texturas ociosas quando uso excede 85% do budget (`4.368 MiB` na Run 4), parando em 75%. **Limitação crítica encontrada:** só evicta slots vistos via descriptor tables (`tabled_lately`), excluindo texturas bindless (`picked by index`), que representam a maioria do acervo! Por isso não aliviou a Run 4. |
| `VICTORY_ALLOCATOR_TRIM` | [host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs#L1445-L1475) | `0` (off) | `1` | `1 / 1 / 1 / 1` | Recria `ID3D12CommandAllocator` antigos (que retêm memória interna do driver) periodicamente a cada **30 s** por padrão. Na Run 4, o gameplay só durou **14 s** (`13:28:21 → 13:28:35`) antes do congelamento — o trim não teve tempo de conter o pico de memória de allocators no início do mundo. |
| `VICTORY_BUDGET_PACK` | [host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs#L2026-L2050) | `0` (off) | `1` | `1 / 1 / 1 / 1` | Empacota pequenos buffers na VRAM (`place` sub-allocator) para economizar alinhamentos de 64 KiB por `CreateCommittedResource`. Ativo nas 4 runs, porém insuficiente frente ao desperdício de `> 3,5 GiB` causado pelo Bug #1. |

#### Reenvio redundante de texturas com `first_level=3` (Bug #2)

Nos logs das Runs 2, 3 e 4, o aviso `WARN victory_gpu::draw: a texture picked by index changed after its upload with nothing to tell of it: uploaded again` disparou repetidamente:
- **Run 2:** `200` ocorrências (`151` com `first_level=3`, `41` com `first_level=1`, `1` com `first_level=2`, `7` com `first_level=0`) — **96,5% com `first_level > 0`**.
- **Run 3:** `206` ocorrências (`141` com `first_level=3`, `47` com `first_level=1`, `18` com `first_level=0`) — **91,3% com `first_level > 0`**.
- **Run 4:** `193` ocorrências (`162` com `first_level=3`, `21` com `first_level=1`, `10` com `first_level=0`) — **94,8% com `first_level > 0`**.

Evidência concreta na Run 4 (`L12606–L12609`): `slot=30980` (`address=0x54c504000`) e `slot=30981` (`address=0x54c508000`) estão empacotados a apenas **`16 KiB` (`0x4000`) de distância**, mas ambos foram fingerprinted com **`bytes=192512`** (`188 KiB`, a cadeia completa a partir do mip 0!). Isso ocorria porque:
1. Com `VICTORY_LEVELS_ON_DEMAND=1`, `resource::held_only()` é `false`, então `upload_from()` ([texture.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/texture.rs#L776)) fazia staging desde o mip 0, e o recheck em [draw.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/draw.rs#L3632) usava `staged_memory(resource)` sem recortar ao intervalo efetivamente visualizado (`texture::title_span(resource, first)`). Qualquer alteração em texturas vizinhas alterava o hash e forçava re-upload espúrio.
2. Quando um slot saía do estado `Recheck` para `Partly` ou `Later` ([descriptor/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/descriptor/host.rs#L1379-L1425)), `w.checked` não era zerado. O slot continuava sendo entregue em passes futuros com o fingerprint antigo congelado (`looks=1`, `frames_after_upload` crescendo a cada frame — p.ex. `slot=30981` disparou **20 vezes** na Run 4!).

---

### 1.3 Memória RAM e Memória Comprometida (Seção 7.2)

> [!WARNING]
> **Memória virtual (commit/pagefile) não substitui RAM física.** Em sistemas com 16 GiB de RAM física (`15,71 GiB` utilizáveis), quando a pressão de VRAM empurra recursos para o segmento compartilhado DXGI (`7.385 MiB` compartilhados com a RAM) **ao mesmo tempo** em que o título + camada de compatibilidade + driver NVIDIA consomem RAM física, o Windows entra em **paginação severa (pagefile thrashing)** — elevando latências de `MakeResident` e `VirtualProtect`/page-faults em ordens de grandeza até travar o loop de renderização.

#### Decomposição das pressões de RAM verificadas nos logs e no código

| Componente de RAM | Evidência nos logs / código | Risco em 16 GiB | Reduzível com segurança? |
|---|---|---|---|
| **Working set do título (Xbox Series S)** | `xmem` reserva `16 + 16 GiB` VA e aloca heaps físicos de `1.162 + 1.277 + 1.356 + 3.977 MiB` (`TileHeap used 3.082 / 3.977 MiB` no `crash.log`, `Game Physical 1.183 MiB`, `Game Virtual 889 MiB`, `Pool 255 MiB`) | Alto (base fixa ~5–6 GiB em gameplay) | Não alterar arquivos do título; respeitar orçamentos na camada |
| **Spill de VRAM para Shared System Memory (DXGI)** | Run 2 alcançou `6.511 MiB` em uso (1.285 MiB acima do orçamento local de `5.226 MiB` → spill direto para RAM); Run 4 ficou em `4.611 MiB` locais + `869 MiB` fragmentados + overhead do driver/SO | **Crítico** (causado pelo Bug #1!) | **Sim — corrigido na Etapa 01** (restaurando `tiles`, economiza `~3,5–3,8 GiB` de VRAM e evita spill para RAM) |
| **Staging buffers de upload de texturas (`UPLOAD` heap em RAM)** | Sem `tiles` e com `held_only() == false`, cada textura fazia staging da cadeia inteira de mips; pool de staging retém blocos até `REST=2,5 s` + `shrink` | Alto durante carga de mundo | **Sim** (Bug #1 corrigido reduz drasticamente bytes em staging; `residency.rs` já limita prefetch sob pressão) |
| **Buffers espelhados (`shadow.rs`) e readback/landing (`land.rs`)** | `buffer_mirror_span_mib=174` registrado no primeiro aviso de pressão (antes do gameplay), crescendo durante gameplay com `846 MiB` de cópias na GPU (`3.298` cópias na Run 4) + buffers `UPLOAD`/`READBACK` para `11,8–15,9 MiB/frame` e snapshots CPU (`86–93 MiB/frame` na Run 4; `328–346 MiB/frame` na Run 3) | Médio–Alto | Parcial na Etapa 02 (reduzir snapshots CPU movendo buffers `>= 1 MiB` para GPU compare onde houver orçamento de VRAM) |
| **Command Allocators + listas D3D12 (`host.rs`, `list/thin.rs`)** | `191` listas abertas/frame na Run 4 (`VICTORY_FRESH_OPEN=0`), `VICTORY_THIN_THREADS=8` gravando streams intermediários; `VICTORY_ALLOCATOR_TRIM=1` só recicla a cada **30 s** | Médio (picos no carregamento) | Sim na Etapa 02 (intervalo de trim adaptativo sob pressão de RAM) |
| **Workers de compilação de pipelines (`pipeline/make.rs`) + driver NVIDIA** | Run 3 (cache rejeitado pelo driver 621.40): `1.037–1.208` pipelines em fila com `2+2` workers; Run 4: `4+2 = 6` workers carregando `17,7 MiB` de library (driver aloca centenas de MiB de heap JIT durante compilação) | Médio (alto com cache frio) | Sim (reduzir para `2–3` workers quando `limited_host_ram()` e/ou cache frio) |
| **Windows + processos em segundo plano** | Na Run 4, `residency::pressured()` já disparou **2 s antes do gameplay** (`13:28:19.399Z`, `physical_free_mib=3046`, `available_commit_mib=5430`). No crash (`13:29:06Z`), `memory.load_percent=97%`, `system.memory.free=440 MiB`, `swap.free=970 MiB` de `27,22 GiB` (pagefile expandido de `9,5 GiB` iniciais para `~11,5 GiB`!) | **Crítico** | Fechar apps em background nos testes A/B + reduzir pegada da camada (Bug #1 + Etapa 02) |

---

### 1.4 Investigação dos Congelamentos e Crashes (Seção 8)

#### Linha do tempo exata da Run 4 (congelamento de 29–30,5 s → crash `0xc0000005`)

1. **`13:28:06.035Z` (`L5763`):** Ainda na tela de carregamento (15 s antes do gameplay), `the card has no room for more; they wait`. Em 5 s (`13:28:02 → 13:28:07`), `free in texture blocks` saltou de `86 MiB` para `875 MiB` por causa do Bug #1.
2. **`13:28:19.399Z` (`L6391`):** `WARN victory_gpu::residency: host memory pressure` (`frame=2296`, `physical_free_mib=3046`, `available_commit_mib=5430`).
3. **`13:28:21.662Z` (`L11461`):** Primeiro frame com DLSS ativo em gameplay (`960×540 → 1920×1080` Performance).
4. **`13:28:33.352Z–13:28:33.357Z` (`L12384–L12427`):** Janela medida de **`11,7 FPS`** (`85,7 ms/frame`, mediana `77,4 ms`, p95 `134,3 ms`, p99 `137,3 ms`, GPU ocupada `60%`, `submitting thread 91,0 ms`, VRAM `4.611 MiB` com `869 MiB` livres nos blocos, `19.518/23.906` slots bloqueados).
5. **`13:28:34.410Z–13:28:34.426Z` (`L12555–L12588`):** Última janela completa de métricas — degradação brusca:
   - Mediana de frame time salta para **`98,4 ms`**, p95/p99/máximo **`384,1 ms`** (8 frames).
   - Ocupação de GPU cai para **`39%`** (`80,5 ms` sem trabalho enfileirado, dos quais `51,2 ms` aguardando a thread de submissão).
   - Thread de submissão sobe para **`93,3 ms`** (`refreshes 48,6 ms` em `5.944` operações, `4.810` sem cópia).
   - `VICTORY_WAIT_RESIDENT` (`resident()`, `ID3D12Device::MakeResident`) registra **`13.000` chamadas, `4.862,1 ms` acumulados, espera máxima `388,0 ms`** (`L12588`), além de `mapped()` (`12.400` chamadas, `1.807,6 ms`, máxima `328,1 ms`, `L12522`).
6. **`13:28:35.252Z–13:28:35.253Z` (`L12606–L12609`) — Última operação concluída antes do congelamento:** 4 avisos consecutivos de re-upload espúrio em `slot=30981` (`0x54c508000`) e `slot=30980` (`0x54c504000`), ambos com `first_level=3`, `bytes=192512`, `looks=1`, `frames_after_upload=13`.
7. **`13:28:35.253Z → 13:29:04Z` (~29 s de congelamento total da renderização):**
   - Nenhuma linha de `victory_gpu` é emitida por 29 segundos.
   - O timer de 10 s de `victory_hle::modules::xmem` (`L12610`, `L12611`, `L12612`: `13:28:36.437Z`, `13:28:46.438Z`, `13:28:56.439Z`) **continua disparando pontualmente** com **`0 noted, 0 reads (0 MB)`** — provando que o processo não travou no kernel do SO como um todo, mas os pipelines de renderização/streaming pararam de produzir/consumir páginas.
   - O relatório interno do título (`victory-20261128-102906-3404.crash.log`) confirma exatamente a duração do congelamento: `Game Timestamp: [T:1023834]` vs último tick de player/script `[T:993348]` = **`30.486 ms` (~30,5 s)**, em `Frame: 1447`, com `Streaming Requests: 1377` e `TileHeap: used (3082Mb) - total (3977Mb)`.
8. **`13:29:04Z` (`unix time 1795872544`, `crashes.log:19-27`) → `13:29:06Z` (`L12613–L12652`):**
   - Exceção não tratada `0xc0000005` (`write 0x0: nothing mapped there`) em `victory-image-b99f876b74d4a77f.dll+0x23cf683` (`rax=0, rbx=0, rbp=0`), disparada por uma thread curta originada diretamente de `KERNEL32.DLL` (`#0 +0x23cf683 → #1 +0x2215c35 → #2 +0x2215eca → #3 KERNEL32.DLL+0x2dda7`), perfil típico de **watchdog de hang (~30 s) do próprio título** forçando crash proposital via null-write ao detectar ausência de progresso de frames, **ou** falha de alocação não verificada sob exaustão de memória.
   - Parâmetros do Breakpad capturados no instante do crash (`L12636–L12641`): **`memory.load_percent = 97%`**, **`system.memory.free = 451.040 KiB` (`440 MiB`)**, **`system.memory.swap.free = 993.776 KiB` (`970 MiB`)** de **`28.546.172 KiB` (`27,22 GiB`)**.

#### Comparação com o crash da Run 2 (`12:56:30.511Z`)

Na Run 2, não houve congelamento de 30 s nem `0xc0000005`: 336 ms após a última janela registrar `6.511 MiB` de VRAM (1.285 MiB acima do orçamento local de `5.226 MiB`) e `frame time` de `3.860,8 ms` (`refreshes 2.114 ms`, `THIN 8.866,8 ms`), **6 threads simultâneas** registraram `ERROR victory_gpu::host: a host command list did not close (0x8007000E E_OUTOFMEMORY)` (`crashes.log:1–14`), encerrando o processo de forma limpa pelo handler `host::fail`.

#### Auditoria de deadlocks e locks

Foram auditadas as ordens de aquisição de locks em `queue/behind.rs`, `list/thin.rs`, `draw.rs`, `host.rs`, `resource.rs`, `pool.rs` e `watch.rs`:
- `Lane::step` (`queue/behind.rs`) libera o lock da fila antes de executar `go()` (que toma o lock de submissão em `host.rs`).
- `let_go_idle` (`resource.rs:2429`) libera explicitamente o lock de `TEXTURES` antes de chamar `slot_evict`.
- `watch.rs` usa guarda sem lock no handler de page-fault (`faults_that_take_no_lock`), com testes de estresse dedicados.
- **Conclusão:** Nenhum deadlock determinístico por inversão de mutex foi identificado no código auditado. A contenção de locks medida na Run 4 existiu (`texture queue lock`: `266 ms` em 5 s — `36 ms` no passe e `230 ms` em outras threads; `submission lock`: `5,1–12,7 ms/frame`), mas insuficiente para explicar 30 s de bloqueio total; a causa primária do travamento está associada à saturação severa de RAM/commit (97% / 96,5%), thrashing de paginação do Windows e stalls síncronos de residência WDDM (`MakeResident` / `mapped()`).

---

## 2. Arquitetura Atual de Renderização

### 2.1 Fluxo completo de um frame (da chamada do título até o Present)

```mermaid
flowchart TD
    T["Threads do Título (game_scarlett_master.exe)<br/>Gravação D3D12X, Descritores em RAM, DirectStorage"] -->|Grava chamadas em buffers| THIN["list/thin.rs (VICTORY_THIN=1)<br/>8 threads victory-list-0..7 traduzem para ID3D12GraphicsCommandList"]
    T -->|ExecuteCommandLists / Signal / Present| BEHIND["queue/behind.rs (VICTORY_ASYNC_SUBMIT=1)<br/>Fila assíncrona + VICTORY_JOIN_PARTS=4/8"]
    T -.->|Escrita em heap de descritores| HSYNC["descriptor/host.rs + heap_marks.rs<br/>Sync in-place (368-387 páginas/frame, 553k-573k slots)"]
    T -.->|DirectStorage / xmem| XMEM["xmem.rs (VICTORY_SOFT_VIEWS=copies) + dstorage.rs<br/>12 workers de I/O + page-table virtual"]

    THIN -->|Listas traduzidas + lista de recursos lidos/escritos| SUB["Thread victory-submit (host.rs, P-cores, Above Normal)"]
    BEHIND -->|Enfileira submissão| SUB
    HSYNC -.->|Espera 1,5-2,7 ms/frame| SUB

    SUB --> WATCH["watch.rs: Consulta write-watch / guards (4,1-4,5 ms)"]
    WATCH --> TEXPASS["draw.rs: Passe de texturas bindless (VICTORY_TEXSPK_PASS_MS=8)<br/>Checa room(), mapeamento, recheck, staging, pool/tiles"]
    TEXPASS --> REFR["host.rs + shadow.rs (victory-wide, 4 threads):<br/>Refreshes de buffers/texturas (32,2-48,6 ms; 5.627-5.944 ops)"]
    REFR --> SNAP["shadow.rs: Snapshots CPU (5,8-6,7 ms; 86-93 MiB/frame)<br/>+ Compute hash/compare na GPU (card_steps)"]
    SNAP --> EXEC["ID3D12CommandQueue::ExecuteCommandLists<br/>(Direct + Copy queues, DLSS via Streamline)"]

    EXEC --> GPU["GPU RTX 3050 6GB<br/>Execução 3D + Compute Compare + DLSS SR 540p→1080p"]
    GPU -->|Fence concluída| RELAY["Thread Relay + land.rs (VICTORY_RELAY=2, 3 threads)<br/>Readback de peças alteradas + merge em RAM do título (21-31 ms)"]
    GPU -->|Present + Tearing| SWAP["DXGI SwapChain (1920x1080 SDR)"]

    PIP["pipeline/make.rs (VICTORY_PIPELINE_WORKERS + 2 screen)<br/>Traduz DXIL/RDNA2 e compila PSOs em background"] -.->|Cache de PSOs| THIN
```

### 2.2 Mapa de threads e pontos de espera / contenção no Intel Core i5-13420H (4P + 4E = 12 threads)

Na CPU híbrida do Nitro V15 (`fast=8` threads lógicas nos 4 P-cores + `4` E-cores), `cores.rs` (`VICTORY_FAST_CORES=2` por padrão) fixa os threads críticos nos 8 threads dos P-cores (`victory-submit`, `victory-wide`, `victory-land`, sync de descritores), enquanto `victory-list-0..7` (nível 3) flutuam pelos 12 threads.

| Grupo de threads | Contagem na Run 4 | Prioridade / Afinidade | Principal custo / gargalo observado |
|---|---:|---|---|
| **Threads do título** | ~10–20 | Normal (sem afinidade forçada) | Esperam `29,8–81,3 ms/frame` no `Present` pela fila de `behind.rs` (`L12404`, `L12575`) |
| **`victory-submit`** (`queue/behind.rs` → `host.rs`) | 1 | Above Normal / P-cores (`fast=8`) | **Gargalo crítico da Run 4 (`91,0–93,3 ms/frame`):** `refreshes` (`32,2–48,6 ms`), `submission lock` (`5,1–12,7 ms`), `snapshots` (`5,8–6,7 ms`), `card copies` (`5,0–5,6 ms`), `write watch` (`4,1–4,5 ms`) |
| **`victory-list-0..7`** (`list/thin.rs`) | 8 (default) | Normal / todos os 12 cores | `267,1–293,2 ms` acumulados/frame (`12.801–15.443` chamadas, `190` listas); alta competição por CPU com `dstorage`, `wide`, `land` e título |
| **`victory-wide`** (`shadow.rs`) | ~4 | Above Normal (`HELPER_PRIORITY=1`) / P-cores | Executa `4.961–5.244` refreshes paralelos/frame; espera por `texture refreshes` totalizou `55,0–62,3 ms` all-threads |
| **Relay + `victory-land`** (`host.rs`, `land.rs`) | 1 + 3 | Above Normal / P-cores | `21,3–30,9 ms/frame` aterrizando `318–326` peças (`7,0–7,1 MiB` de páginas novas/frame) + `9,8–10,8 ms` esperando readback da GPU |
| **Descriptor Heap Sync** (`descriptor/host.rs`) | 1+ | Above Normal / P-cores | `16,94–23,72 ms/frame` varrendo `553.544–573.269` slots em `368–387` páginas alteradas (`23–24,2 MiB` lidos/frame) |
| **`victory-pipelines`** (`pipeline/make.rs`) | `4 + 2 = 6` | Lowest (4) / Below Normal (2 screen) | Inativa em gameplay na Run 4 (cache quente, `0 being made`), mas consumiu recursos no boot e saturava na Run 3 (`1.037–1.208` pendentes) |
| **`dstorage`** (`victory-hle/src/modules/dstorage.rs`) | 12 (default) | Normal | Leitura assíncrona de pacotes do jogo; disputa CPU/RAM durante streaming intenso |
| **Locks críticos identificados** | — | — | 1) `Submission lock` (`5,1–12,7 ms/frame` na `victory-submit`); 2) `TextureQueue lock` (`266 ms` em 5 s: `62.225` aquisições, `204 ms` de espera ao anotar registros); 3) `Views lock` (`90 ms` em 5 s); 4) `MakeResident` / `mapped()` síncronos (`328–388 ms` pico) |

---

## 3. Comparação dos Quatro Logs

### 3.1 Tabela comparativa consolidada

| Dimensão / Métrica | Run 1 (`124723-13428`) | Run 2 (`125329-13084`) | Run 3 (`131745-9072`) | Run 4 (`132722-3404`) |
|---|---:|---:|---:|---:|
| **Linhas / Duração** | 3.920 / ~2 min 23 s | 13.006 / ~3 min 00 s | 11.537 / ~3 min 34 s | 12.652 / ~1 min 42 s (incl. 29 s freeze) |
| **Fase alcançada** | **Apenas menu/intro** (0 DLSS, 11 draws/frame) | Menu → carregamento → **início do mundo** (DLSS 68 frames) | Menu → carregamento → **gameplay** (DLSS 182 frames) | Menu → carregamento → **gameplay** (DLSS 39 frames) |
| **Driver NVIDIA** | `617.14.0` | `617.14.0` | `621.40.0` (cache rejeitado `0x887E0002`) | `621.40.0` (cache quente `8,0 → 17,7 MiB`) |
| **Render / Saída / DLSS** | `720p → 1080p` Quality (30 fps cap) | `720p → 1080p` Quality (30 fps cap) | `540p → 1080p` Performance (30 fps cap) | `540p → 1080p` Performance (60 fps cap) |
| **Switches divergentes** | `TEX_POOL=1`, `ROOM=90%`, `TARGETS=1280`, `CARD_BUF=941`, `THIN=1`, `JOIN=8`, `PW=2`, `LOD=1`, `MIN_KB=1024` | Idêntico à Run 1 | `TEX_POOL=0`, `ROOM=70%`, `TARGETS=1792`, `CARD_BUF=256`, `MEM_CARD=512`, `THIN=0`, `JOIN=1`, `PW=2`, `LOD=1`, `MIN_KB=256` | `TEX_POOL=1`, `ROOM=78%`, `TARGETS=1600`, `CARD_BUF=768`, `MEM_CARD=768`, `THIN=1`, `JOIN=4`, `PW=4`, `LOD=1`, `MIN_KB=256` |
| **FPS — Menu / Vídeo** | `30,0 FPS` (`33,3 ms`) | `30,0 FPS` (`33,3 ms`) | `21,5–30,0 FPS` (com 966–1.164 PSOs compilando) | `43,3–60,0 FPS` (menu 60 cap; vídeo 30 fps) |
| **FPS — Carregamento** | N/A | `20,3 → 0,4–3,6 FPS` | `1,0–8,3 FPS` (pior pico `5.324 ms`) | `18,6–29,8 FPS` → `0,6 FPS` transição |
| **FPS — Gameplay (real, sem FG)** | N/A | `0,3–3,6 FPS` (mediana final `7.683,9 ms`, PSOs pendentes `1.114`) | `1,7–2,4 FPS` (medianas `541,8–595,1 ms`, PSOs pendentes `1.037`) | **`11,7 FPS`** (`85,7 ms`; medianas `77,4` e `98,4 ms`, p95 `134,3 / 384,1 ms`) |
| **GPU ocupada (gameplay)** | 3% (menu) | 1% (totalmente limitado por CPU/OOM) | 23–34% | **39–60%** |
| **`tiles` (`LEVELS_ON_DEMAND`)** | **0** (quebrado por Bug #1) | **0** (quebrado por Bug #1) | **Ativo:** `2.997–4.152` vivas, `54–58 MiB` usados / **`3.773–4.777 MiB` economizados** | **0** (quebrado por Bug #1) |
| **VRAM usada / Orçamento / Blocos livres** | `1.151 / 5.233 / 29 MiB` | `6.511 / 5.226 / 491 MiB` (pico blocos livres `1.070 MiB`) | `3.486 / 5.233 / 0 MiB` (`TEX_POOL=0`) | **`4.611 / 5.139 / 869 MiB`** (linha `4.008 MiB`) |
| **Fila de texturas (total / due / bloqueadas em 5s)** | `0 / 0 / 0` | `30.945 / 17` (`3.174/3.591` bloqueadas) | `24.429 / 17.622` (`0` bloqueadas no fim; `35.906` enviadas, `13.462 MiB`) | **`22.174 / 1.218`** (**`19.518/23.906` bloqueadas**; só `6.495` enviadas, `2.017 MiB`) |
| **Avisos de re-upload (`first_level=3` / total)** | `0 / 0` | `151 / 200` (75,5%) | `141 / 206` (68,4%) | **`162 / 193`** (83,9%; 94,8% `first_level > 0`) |
| **Submitting thread / Refreshes / No-copy** | `0,6–0,8 ms` / `0,0 ms` | `2.581,6 ms` / `2.114,1 ms` (`3.714/4.863`) | `70,5–110,5 ms` / `15,2–20,3 ms` (`6.430/7.326`) | **`91,0–93,3 ms`** / **`32,2–48,6 ms`** (`4.591/5.627` e `4.810/5.944`) |
| **Compares de buffers na CPU** | `0 MiB` | `0 MiB` (em gameplay inicial) | `398,9–489,2 MiB/frame` (`CARD_BUF=256`) | **`86,2–93,2 MiB/frame`** (`72,9–78,6 MiB` em `>= 1 MiB`) |
| **`THIN` (todas as threads)** | `0,6 ms` (83 chamadas) | `8.866,8 ms` (64.808 chamadas) | Desligado (`VICTORY_THIN=0`) | **`267,1–293,2 ms`** (`12.801–15.443` chamadas) |
| **`MakeResident` acumulado / máx.** | Irrelevante | N/D | `72.000x` / **`28.054,3 ms`** / máx. `293,8 ms` | `13.000x` / `4.862,1 ms` / máx. **`388,0 ms`** |
| **Pressão de RAM física** | Não | Sim (`12:55:33Z`, `phys=3801`, `commit=3455 MiB`) | Sim (`13:19:07Z`, `phys=2680`, `commit=6911 MiB`) | Sim (`13:28:19Z`, `phys=3046`, `commit=5430 MiB` → crash `phys=440`, `commit=970 MiB`, `97%`) |
| **Desfecho** | Saída normal no menu | **Crash** `6× E_OUTOFMEMORY (0x8007000E)` ao fechar command list | **Estável (sem crash)**; encerrada manualmente pelo usuário | **Congelamento 29–30,5 s → Crash `0xc0000005` write `0x0`** |

### 3.2 Síntese diferencial das quatro execuções

- **Run 1 vs Run 2:** Mesma configuração; Run 1 não entrou no mundo. Run 2 entrou no mundo com cache de pipelines praticamente vazio (`1` early pipeline), sem `tiles` (Bug #1), e com `VICTORY_TEXTURE_ROOM_PERCENT=90%` permissivo demais: a VRAM estourou para `6.511 MiB`, colapsou o commit e falhou com `0x8007000E` em `Close()`.
- **Run 3 vs Run 4 (prova experimental natural do Bug #1):** Run 3 desligou `VICTORY_TEXTURE_POOL=0` mantendo `VICTORY_LEVELS_ON_DEMAND=1`. Resultado: `tiles` funcionou, manteve a VRAM em `3.486 MiB` (`-1.125 MiB` vs Run 4!), enviou **5,5× mais texturas** (`35.906` / `13.462 MiB` vs `6.495` / `2.017 MiB` na Run 4) e **não congelou nem crashou**. O FPS baixo da Run 3 (`1,7–1,8 FPS`) **não** foi causado por `tiles`, e sim por três fatores independentes: (1) driver atualizado `617.14 → 621.40` invalidou o pipeline library (`1.037–1.208` PSOs compilando em tempo real + `712–4.938` draws descartados); (2) `VICTORY_CARD_BUFFERS_MB=256` jogou `399–489 MiB/frame` de compares para a CPU; (3) `VICTORY_THIN=0` e `VICTORY_JOIN_PARTS=1`.
- **Run 4:** Aproveitou o pipeline library salvo pela Run 3 (`8,0 → 17,7 MiB`, `0 being made`), `THIN=1`, `JOIN_PARTS=4` e `CARD_BUFFERS_MB=768`, saltando para **`11,7 FPS` reais** — mas ao religar `VICTORY_TEXTURE_POOL=1` junto com `LEVELS_ON_DEMAND=1`, reativou o Bug #1: bloqueou `81,6%` das novas texturas (causando texturas ausentes e modelos simplificados), desperdiçou `869 MiB` em blocos fragmentados e exauriu a RAM/commit até o congelamento de 30 s.

---

## 4. Causas Confirmadas e Hipóteses

Todas as hipóteses investigadas na Etapa 01 são classificadas abaixo segundo os critérios obrigatórios (`confirmada`, `provável`, `descartada`, `inconclusiva`):

| # | Hipótese / Mecanismo | Classificação | Evidências objetivas |
|---|---|---|---|
| H1 | `VICTORY_TEXTURE_POOL=1` intercepta `CreateReservedResource` quando `VICTORY_LEVELS_ON_DEMAND=1`, anulando `tiles` e `held_only()`, alocando cada textura streaming duas vezes e fragmentando o pool em padrão ~50% (`869 MiB` na Run 4 / `1.070 MiB` na Run 2). | **Confirmada** | Código em [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L1743-L1768) e `host_texture_as`; Run 3 (`POOL=0`) teve `2.997–4.152` texturas tiled economizando `3.773–4.777 MiB`; Runs 1/2/4 (`POOL=1`) tiveram `0` texturas tiled e explosão imediata de blocos livres em 5–6 s antes de qualquer eviction. |
| H2 | A renderização incompleta (texturas ausentes e LODs/modelos simplificados) na Run 4 resulta do bloqueio massivo de admissão de novas texturas na fila bindless (`19.518/23.906` = 81,6% retidas), agravado por `668 MiB` ainda reservados para render targets (`targets` resetaram timer de 20 s) e pelos `869 MiB` presos nos blocos fragmentados do pool. | **Confirmada** | Run 4 `L5763` (`no room` 15 s antes do gameplay), `L12418` (`4.411` vs linha `4.008 MiB`, `668 MiB` targets), `L12421` (`19.518` held back), apenas `6.495` texturas enviadas vs `35.906` na Run 3; `crash.log` mostra `Streaming Requests: 1377` pendentes. |
| H3 | `VICTORY_LEVELS_ON_DEMAND=1` contribui para o congelamento da Run 4. | **Confirmada** *(indiretamente, quando combinado a `VICTORY_TEXTURE_POOL=1`)* | Sozinho (Run 3 com `POOL=0`), `LEVELS_ON_DEMAND=1` foi **benéfico e estável** (`-3,77 GiB` VRAM, sem congelamento). Combinado a `POOL=1` (Runs 2 e 4), o Bug #1 desligou `held_only()` sem ligar `tiles`, multiplicando VRAM e staging em RAM e disparando os reenvios de `first_level=3`. |
| H4 | Os avisos de reenvio com `first_level=3` (95% dos casos na Run 4) decorrem de fingerprinting além do intervalo visualizado (invadindo texturas vizinhas a `16 KiB`) combinado à não limpeza de `w.checked` em `partly()`/`later()`. | **Confirmada** | Código em [draw.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/draw.rs#L3632) e [descriptor/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/descriptor/host.rs#L1379-L1425); Run 4 `L12606–L12609` (`slot=30980` `0x54c504000` e `slot=30981` `0x54c508000` com `bytes=192512`, `looks=1` repetido 20×). |
| H5 | Os `869 MiB` livres internamente nos blocos do texture pool são 100% desperdício irrecuperável. | **Descartada** *(parcialmente falsa)* | Externamente (DXGI/SO) são irrecuperáveis enquanto houver `>= 1` recurso vivo no bloco de 64 MiB (`pool.rs` `shrink()`); internamente, trechos que saíram de `resting` (`> 2,5 s`) são reutilizáveis por novas texturas de tamanho `<=` buraco contíguo — mas na Run 4 a admissão estava bloqueada por `room()`. |
| H6 | O crash da Run 2 (`0x8007000E` em 6 command lists) foi causado por exaustão de VRAM (`6.511 MiB` vs `5.226 MiB`) + queda de commit. | **Confirmada** | Run 2 `L3695` (`available_commit_mib=3455`), `L12925` (`6511 MB in use`), `L12999–L13006` e `crashes.log:1–14`. |
| H7 | O congelamento de 29–30,5 s da Run 4 foi causado por saturação severa de RAM física (`97%`, `440 MiB` livres) e commit (`96,5%`, `970 MiB` livres de `27,22 GiB`), provocando paginação intensa e stalls síncronos de residência D3D12/WDDM (`MakeResident` até `388,0 ms`). | **Confirmada** *(fator primário)* | Run 4 `L6391` (pressão pré-gameplay), `L12555` (`longest 384,1 ms`), `L12588` (`MakeResident 388,0 ms`), `L12610–L12612` (`xmem` vivo com `0` leituras por 29 s), `L12636–L12641` (97% RAM / 96,5% commit). |
| H8 | A exceção `0xc0000005` (`write 0x0` em `victory-image-...dll+0x23cf683`) ao final dos 30,5 s de congelamento da Run 4 é um aborto intencional do watchdog de hang do título (ou null-deref por falha de alocação sob 97% de RAM). | **Provável** | Intervalo exato `[T:1023834] - [T:993348] = 30.486 ms` (`crash.log`), stack de 3 frames direto de `KERNEL32.DLL` (`crashes.log:23–27`), registradores zerados (`rax=rbx=rbp=0`). Não confirmável em 100% sem símbolos/análise do binário proprietário (fora do escopo). |
| H9 | Deadlock determinístico de mutex em `queue/behind.rs`, `list/thin.rs` ou `resource.rs::slot_evict` causou o congelamento da Run 4. | **Descartada** | Auditoria de lock-order confirma liberação de `TEXTURES` antes de `slot_evict` (`resource.rs:2429`) e liberação da fila de `Lane` antes de `go()`; além disso, `VICTORY_SLOT_EVICT` não atuou de forma massiva sobre slots bindless. |
| H10 | O gargalo de frame rate em gameplay na Run 4 (`11,7 FPS`, GPU a `39–60%`) é **CPU-bound na camada de compatibilidade**, dominado por `victory-submit` (`91–93,3 ms`) e `refreshes` redundantes (`4.810/5.944` no-copy). | **Confirmada** | Run 4 `L12406–L12408` e `L12577–L12579`: GPU ociosa `34,3–80,5 ms/frame` (`31,9–51,2 ms` atrás da `victory-submit`); `refreshes` consomem `32,2–48,6 ms` dos `91–93,3 ms`. |
| H11 | `VICTORY_THIN_THREADS=8` (default) gera oversubscription e contenção na CPU híbrida 4P+4E (`12` threads) quando concorre com `12` workers de `dstorage`, `4` `victory-wide`, `3` `victory-land` e threads do título. | **Provável** | `list::thin` acumula `267,1–293,2 ms` em 8 threads/frame (`L12403`, `L12574`), excedendo o orçamento de 8 threads de P-cores; requer validação A/B isolada de `VICTORY_THIN_THREADS` (4 vs 6 vs 8). |
| H12 | `VICTORY_ALLOCATOR_TRIM=1` e `VICTORY_SLOT_EVICT=1` não impediram a falha da Run 4 por limitações de escopo e temporização (trim a cada 30 s vs gameplay de 14 s; eviction limitada a slots de tabela). | **Confirmada** | Código em [host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs#L1445-L1475) e [resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L2427-L2490); `play.rs` ativou ambos (`=1`) nas 4 runs. |
| H13 | A queda de 60% → 39% de GPU no segundo final da Run 4 tem parcela causada por throttling térmico/energético do notebook além da saturação de RAM. | **Inconclusiva** | Os logs atuais não registram temperatura/clock de CPU/GPU ou potência do Nitro V15; deve ser controlado na metodologia A/B (modo Desempenho na tomada + monitoramento externo). |

---

## 5. Classificação dos Gargalos

| Prioridade | Categoria | Gargalo específico | Custo medido (Run 4 gameplay) | Endereçado na Etapa 01? |
|---|---|---|---|---|
| **P0 (Bloqueante)** | VRAM / Estabilidade | Conflito `TEXTURE_POOL=1` × `LEVELS_ON_DEMAND=1` (Bug #1): anula `tiles`, fragmenta `869 MiB`, bloqueia `81,6%` das texturas e estoura RAM/VRAM | `~3,7 GiB` VRAM desperdiçada; `19.518/23.906` slots bloqueados; crash/freeze | **Sim (corrigido)** |
| **P0 (Bloqueante)** | Corretude / Streaming | Re-uploads espúrios com `first_level=3` + `w.checked` obsoleto (Bug #2) | `193` reenvios espúrios na Run 4 (`94,8%` `first_level > 0`), último evento antes do freeze | **Sim (corrigido)** |
| **P1 (Crítico — Etapa 02)** | CPU (`victory-submit`) | Refreshes de recursos na thread de submissão (`5.627–5.944` ops/frame, **`81%` sem cópia**) | **`32,2–48,6 ms/frame`** (de `91,0–93,3 ms` totais da thread) | Registrado p/ Etapa 02 |
| **P1 (Crítico — Etapa 02)** | CPU + RAM | Comparações/snapshots de buffers na CPU (`86,2–93,2 MiB/frame`, dos quais `72,9–78,6 MiB` em buffers `>= 1 MiB`) | `5,8–6,7 ms` snapshots + `7,5–8,4 ms` scan em `land.rs` + alto tráfego de RAM | Registrado p/ Etapa 02 |
| **P1 (Crítico — Etapa 02)** | RAM (16 GiB) | Pressão de RAM/commit pré-gameplay (`phys_free=3046 MiB` antes do mundo) + `ALLOCATOR_TRIM` de 30 s + `SLOT_EVICT` sem cobertura bindless | Saturação de `97%` RAM / `96,5%` commit → paginação + `MakeResident 388 ms` | Telemetria adicionada; otimização na Etapa 02 |
| **P2 (Alto — Etapa 02)** | CPU (Multithreading) | Tradução `VICTORY_THIN` (`267,1–293,2 ms` all-threads em 8 workers) + `descriptor` heap sync (`16,9–23,7 ms`, `553k–573k` slots/frame) + `land.rs` (`21,3–30,9 ms`) | `> 300 ms` de tempo de CPU acumulado/frame competindo em 4P+4E | Registrado p/ Etapa 02 |
| **P2 (Alto — Etapa 02)** | Sincronização / Locks | `Submission lock` (`5,1–12,7 ms/frame`), `TextureQueue lock` (`266 ms/5 s`), espera no `Present` (`29,8–81,3 ms/frame`) | Latência de cauda (`p95 134–384 ms`) | Registrado p/ Etapa 02 |
| **P3 (Secundário agora)** | GPU (RTX 3050) | Carga de renderização 3D em `540p → 1080p` DLSS Performance | GPU ocupada em apenas **`39–60%`** (`6,4 ms` GPU line; até `80,5 ms` ociosa/frame) | **Não é o limitante atual** |

---

## 6. Baseline do Hardware-Alvo

Baseline estabelecida a partir da **Run 4** (`victory-nvidia-play-20261128-132722-3404.log`, perfil `Play-RTX3050.cmd`, `540p → 1080p` DLSS Performance, Frame Generation **desligado**, cache de pipelines aquecido, driver NVIDIA `621.40.0`):

### 6.1 Métricas separadas por fase do título

| Fase | Janela temporal (Run 4) | FPS real | Frame time médio / mediana | P95 / P99 / Máx | Draws/frame | GPU ocupada | Qualidade / Integridade |
|---|---|---:|---:|---:|---:|---:|---|
| **Menu / UI** | `13:27:31–13:27:52Z` | `43,3–60,0 FPS` | `16,7–23,1 ms` | — | `1–11` | ~0–3% | Normal (`0` bloqueios) |
| **Vídeo / Transição inicial** | `13:27:57–13:28:02Z` | `30,0 FPS` | `33,3–33,4 ms` | — | `10` | ~0% | Normal (`0` bloqueios) |
| **Carregamento de mundo** | `13:28:07–13:28:18Z` | `18,6–29,8 FPS` | `33,5–53,6 ms` | — | `8–11` | ~0–5% | **Degradada:** bloqueio de texturas já ativo (`13:28:06Z`), `875 MiB` fragmentados |
| **Entrada no mundo (1º bloco 3D)** | `13:28:21–13:28:27Z` | `0,6 FPS` | `1.659,2 ms` | — | `1.634` (`2.142` drop) | baixa | `4.441 MiB` VRAM, `18.119` slots na fila |
| **Gameplay — Janela 1 (referência)** | `13:28:28–13:28:33.35Z` | **`11,7 FPS`** | `85,7 ms` / **mediana `77,4 ms`** | **`134,3 / 137,3 / 137,3 ms`** | `1.077` (`132` sem PSO, `250` RT/indiretos) | **`60%`** | **Incompleta:** `19.518/23.906` texturas bloqueadas, `22.174` slots esperando, texturas ausentes e LOD simplificado |
| **Gameplay — Janela 2 (pré-freeze)** | `13:28:33.35–13:28:34.41Z` | `~10,2 FPS` *(1/mediana)* | **mediana `98,4 ms`** | **`384,1 / 384,1 / 384,1 ms`** | — | **`39%`** | **Colapso iminente:** `submitting 93,3 ms`, `MakeResident 388,0 ms`, seguido de freeze de `29–30,5 s` e crash `0xc0000005` |

### 6.2 Vetor de métricas detalhadas da baseline (Gameplay — Run 4)

- **Thread de submissão (`victory-submit`):** `91,0–93,3 ms/frame` (`refreshes 32,2–48,6 ms` em `5.627–5.944` ops, sendo `4.591–4.810` no-copy; `snapshots 5,8–6,7 ms`; `submission lock 5,1–12,7 ms`; `card copies 5,0–5,6 ms`; `write watch 4,1–4,5 ms`; `heap sync wait 1,5–2,7 ms`).
- **Tradução `THIN`:** `267,1–293,2 ms/frame` (soma das 8 threads; `12.801–15.443` chamadas em `190–191` listas).
- **Descriptor Heap Sync:** `16,94–23,72 ms/frame` (`368–387` páginas, `553.544–573.269` slots examinados, `23,0–24,2 MiB` lidos).
- **Relay / Landing:** `21,3–30,9 ms/frame` (`318–326` peças, `7,0–7,1 MiB` de páginas modificadas, `9,8–10,8 ms` esperando readback).
- **Compares CPU de buffers:** `86,2–93,2 MiB/frame` (`72,9–78,6 MiB` em cópias `>= 1 MiB`).
- **VRAM:** `4.611 MiB` em uso / orçamento `5.139 MiB` / `869 MiB` livres nos blocos / `668 MiB` reserva de render targets / `1 MiB` reserva de buffers → `4.411 MiB` vs linha `4.008 MiB` (`78%`).
- **Fila de texturas:** `22.174` slots na fila, `1.218` prontos (`due`, mais antigo há 14 frames), `601` sem memória, `250` parciais, `1.670` em `recheck`; `6.495` texturas enviadas (`2.017 MiB`).
- **RAM / Commit (no crash):** `97%` RAM (`440 MiB` livres de `15,71 GiB`), `96,5%` commit (`970 MiB` livres de `27,22 GiB`).

---

## 7. Resultados dos Testes A/B e Metodologia Experimental

### 7.1 Registro explícito de impedimento dos testes A/B interativos nesta sessão

> [!CAUTION]
> **Impedimento técnico registrado (conforme Seção 12):** Não foi possível executar testes A/B interativos em tempo real com o título nesta sessão automatizada pelos seguintes motivos objetivos:
> 1. **Ausência de capturas offline de replay:** Verificado em `%LOCALAPPDATA%\victory` (contém apenas `cache`, `data`, `logs` e `mfg-unlocker`); não há traces gravados para `tests/replay.rs`.
> 2. **Execução interativa proprietária:** Medir corretamente a mesma cena/checkpoint de gameplay (e diferenciar menu, carregamento, vídeo, cutscene e gameplay, além de inspecionar visualmente texturas ausentes e LODs) requer iniciar a janela gráfica DirectX 12 do executável proprietário (`game_scarlett_master.exe`), navegar interativamente até o mesmo checkpoint e manter câmera/posição fixas no notebook com estado energético controlado.
> 3. **Compromisso de integridade:** Conforme as restrições obrigatórias, **nenhum número de benchmark foi estimado ou inventado** para o código pós-fix.

### 7.2 Evidências naturais cross-run já extraídas dos 4 logs (com confundidores documentados)

Embora os 4 logs históricos não sejam testes A/B estritamente isolados (houve alteração simultânea de múltiplas variáveis e atualização de driver), eles fornecem duas comparações factuais de alto valor diagnóstico:

| Comparação histórica | Efeito observado | Variáveis confundidoras (impedem atribuição exclusiva de FPS) | Validade |
|---|---|---|---|
| **Run 3 (`TEXTURE_POOL=0`, `LOD=1`) vs Run 4 (`TEXTURE_POOL=1`, `LOD=1`)** | Na Run 3, `tiles` funcionou (`2.997–4.152` texturas, `3.773–4.777 MiB` economizados), VRAM caiu para `3.486 MiB`, texturas enviadas subiram **5,5×** (`35.906` vs `6.495`) e não houve crash/freeze. Na Run 4, `tiles` = `0`, `869 MiB` fragmentados, `81,6%` bloqueadas e freeze/crash. | Run 3 tinha driver recém-atualizado (cache frio, `1.037` PSOs compilando), `CARD_BUFFERS_MB=256`, `THIN=0`, `JOIN_PARTS=1`, `ROOM=70%`. Por isso o FPS da Run 3 (`1,7`) não pode ser comparado ao da Run 4 (`11,7`), mas o efeito sobre `tiles` e VRAM é **determinístico e confirmado no código**. | **Válida para VRAM/`tiles`/admissão**; inválida para FPS |
| **Run 2 (`ROOM=90%`, `720p Quality`, cache frio) vs Run 4 (`ROOM=78%`, `540p Perf`, cache quente)** | Run 2 estourou `6.511 MiB` de VRAM (`E_OUTOFMEMORY`); Run 4 conteve VRAM em `4.611 MiB` mas bloqueou `81,6%` das texturas e ainda exauriu RAM física (97%). | Diferença de resolução interna, driver (`617.14` vs `621.40`), cache de PSOs (`1` vs `2.028` early) e `CARD_BUFFERS_MB` (`941` vs `768`). | **Válida para diagnóstico qualitativo**; requer A/B controlado |

### 7.3 Protocolo A/B controlado para execução pós-compilação no Nitro V15

**Invariantes obrigatórios em todos os testes:**
- Compilar primeiro o binário de produção da branch `feat/low-spec-diagnostics`: `cargo build --release -p victory`.
- Notebook conectado à tomada, perfil de energia **Desempenho**, aplicativos pesados em segundo plano fechados (navegadores/IDEs), mesmo driver (`621.40.0`), mesmo estado de cache de pipelines (já aquecido pela Run 4), mesmo checkpoint/câmera fixa por 60 s em gameplay, sem Frame Generation (`--no-framegen-ready`, `--dlss performance`, `--series-s`).
- Registrar separadamente: (1) menu, (2) carregamento, (3) cutscene/vídeo, (4) gameplay estacionário 60 s (FPS real, P50/P95/P99, `host memory`, `pool state`, `tiles`, `queue due/held`, `refreshes`, `submitting thread`, GPU %) e (5) **inspeção visual + contagem de texturas enviadas e slots bloqueados** (qualquer ganho de FPS acompanhado de recursos ausentes é inválido).

**Linha base de comando pós-fix (B0 — mesma configuração da Run 4, agora com Bug #1, Bug #2 e telemetria):**
```cmd
target\release\victory.exe play "<CAMINHO>\game_scarlett_master.exe" --series-s --dlss performance --no-framegen-ready --fps 60 --set VICTORY_THIN=1 --set VICTORY_JOIN_PARTS=4 --set VICTORY_CARD_BUFFERS_MB=768 --set VICTORY_MEMORY_CARD_MB=768 --set VICTORY_TEXTURE_POOL=1 --set VICTORY_RIPE_BLOCKS=0 --set VICTORY_TEXTURE_ROOM_PERCENT=78 --set VICTORY_CARD_ROOM_FOR_TARGETS_MB=1600 --set VICTORY_LEVELS_ON_DEMAND=1 --set VICTORY_LEVELS_MIN_KB=256 --set VICTORY_PIPELINE_WORKERS=4
```

**Matriz de 7 experimentos isolados (alterar APENAS 1 variável por teste em relação a B0):**

| ID | Variável isolada | A (Controle = B0) | B (Variante) | Métricas-chave esperadas nos logs (novos + existentes) |
|---|---|---|---|---|
| **AB-1** | `VICTORY_LEVELS_ON_DEMAND` | `1` (com fix Bug #1) | `0` (ativa `held_only()`, desativa `tiles`) | `tiles` VRAM economizada vs VRAM total, `pool state` (`held`/`free`/`resting`), `host memory` (`phys_free`, `shared VRAM`, `staging`), texturas enviadas e qualidade de mipmaps |
| **AB-2** | `VICTORY_TEXTURE_POOL` | `1` (com fix Bug #1) | `0` | `MakeResident` (tempo/chamadas), `pool state` (fragmentação), `host memory`, estabilidade de frame time P95/P99 |
| **AB-3** | Política de admissão de texturas (`VICTORY_TEXTURE_ROOM_PERCENT`) | `78` | `85` *(e `72` se houver spill)* | `slots held back for room`, `queue due`, `shared VRAM` (`host memory`), qualidade visual (ausência de texturas) |
| **AB-4** | Reservas de VRAM (`VICTORY_CARD_ROOM_FOR_TARGETS_MB` / `VICTORY_CARD_BUFFERS_MB` — testar uma por vez!) | `TARGETS=1600` (4a); `CARD_BUF=768` (4b) | `TARGETS=1280` (4a); `CARD_BUF=512` e `900` (4b) | Desbloqueio da fila de texturas (`kept for render targets`), CPU compares (`MiB/frame`), `snapshots ms`, VRAM usada |
| **AB-5** | Workers de pipelines (`VICTORY_PIPELINE_WORKERS`) | `4` | `2` (cache quente e cache frio) | `host memory` (pico de commit/RAM no boot), tempo até `0 being made`, contenção de CPU em carregamento |
| **AB-6** | Threads de tradução `THIN` (`VICTORY_THIN_THREADS`) | `8` (default) | `4` e `6` | `list::thin` ms totais, `victory-submit` ms, P50/P95/P99 de frame time em CPU híbrida 4P+4E |
| **AB-7** | Tradução assíncrona `VICTORY_THIN` | `1` | `0` | FPS real, tempo de thread do título, `victory-submit`, `Present wait`, memória de streams |

---

## 8. Correções Implementadas e Instrumentação Adicionada

Todas as alterações foram estritamente mínimas, justificadas pelas evidências dos logs e protegidas por testes automatizados, sem refatoração arquitetural ampla e sem desativar sincronizações ou watchdogs.

### 8.1 Correção #1 — Bypass do texture pool para `CreateReservedResource` (`VICTORY_LEVELS_ON_DEMAND=1`)

- **Arquivo:** [crates/victory-gpu/src/resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs#L2962-L3055)
- **Problema:** `host_texture_as(..., reserved=true)` enviava recursos reservados ao `crate::pool::texture`, criando placed resources não-tiled que falhavam em `tiles::Tiled::make`, eram descartados para `resting` e realocados em duplicidade.
- **Solução:** Extraída função pura `use_texture_pool(reserved, title_fills, sample_count, has_clear, readable_layout) -> bool` exigindo `!reserved` antes de consultar `pool::texture`.
- **Impacto esperado:** Permite usar `VICTORY_TEXTURE_POOL=1` (evitando as `72.000` chamadas de `MakeResident` / `28 s` da Run 3 para texturas normais) **junto** com `VICTORY_LEVELS_ON_DEMAND=1` (recuperando os `~3,7 GiB` de economia de VRAM de `tiles` e eliminando a fragmentação de `869 MiB` em tabuleiro de xadrez). Compatibilidade preservada integralmente para GPUs de alta VRAM (quando `LEVELS_ON_DEMAND=0`, o comportamento é idêntico ao anterior).

### 8.2 Correção #2 — Recorte do fingerprint de recheck ao intervalo visualizado e limpeza de `w.checked`

- **Arquivos:**
  - [crates/victory-gpu/src/draw.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/draw.rs#L3632-L3637) e [crates/victory-gpu/src/draw.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/draw.rs#L5964-L5976)
  - [crates/victory-gpu/src/descriptor/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/descriptor/host.rs#L1379-L1425)
- **Problema:** Quando `held_only() == false`, views com `first_level > 0` faziam fingerprint sobre toda a memória desde o mip 0 (invadindo texturas vizinhas empacotadas a 16 KiB), e `TextureQueue::later` / `partly` deixavam `w.checked` com o hash obsoleto.
- **Solução:**
  1. Adicionada função `recheck_span(staged, viewed)` em `draw.rs` para restringir o intervalo de fingerprint de recheck à interseção com `texture::title_span(resource, first)`.
  2. Em `TextureQueue::later()` e `TextureQueue::partly()`, `w.checked` agora é zerado (`(0, 0, 0, 0, 0)`) ao sair do estado `Recheck`.
- **Impacto esperado:** Elimina os `~150–162` falsos re-uploads de texturas com `first_level > 0` (especialmente `first_level=3`), economizando largura de banda de staging/CPU e evitando ciclos repetidos no `TextureQueue`.

### 8.3 Instrumentação leve adicionada (overhead desprezível em produção)

Reutilizando os mecanismos já existentes do `Meter` (emissão a cada **5 segundos**, portanto ~0,001% de overhead no build release) e reaproveitando a mesma consulta DXGI `video_memory()`:

1. **Telemetria de RAM física, commit, processo e VRAM compartilhada (`host memory`):**
   - [crates/victory-gpu/src/residency.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/residency.rs#L138-L161): `HostMemorySnapshot` e `host_memory_snapshot()` reutilizando `GlobalMemoryStatusEx` já presente em `memory_status()`.
   - [crates/victory-gpu/src/host/panel.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host/panel.rs#L164): exposição `pub(super) fn process_memory()` (`K32GetProcessMemoryInfo` → `WorkingSetSize` e `PagefileUsage`/Private Bytes).
   - [crates/victory-gpu/src/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs#L9920-L9940): registra a cada 5 s: `physical free/total MiB (load %)`, `commit free/total MiB`, `working_set`, `private`, `shared VRAM used/budget`, `staging MiB`, `buffer_mirrors MiB`, `pressure` e `critical`.
2. **Telemetria de fragmentação real do pool (`pool state`):**
   - [crates/victory-gpu/src/pool.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/pool.rs#L410-L452): `PoolSummary`, `PoolSummary::from_census` e `summaries()` separando `blocks`, `total`, `held`, `free` imediato (`ranges`, `largest KiB`, `wide >= 1 MiB`), `resting` (indisponível por 2,5 s) e blocos `empty` para os pools de texturas e staging.
   - [crates/victory-gpu/src/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs#L9941-L9962): emite `pool state` a cada 5 s quando houver blocos alocados.

*(Métricas de frame time P50/P95/P99, FPS reais, tempo de preparação, refreshes/no-copy, locks, pipelines pendentes e progresso da fila de texturas já existiam e foram integralmente preservadas sem duplicação.)*

---

## 9. Arquivos Modificados

| Arquivo | Linhas alteradas (`git diff`) | Finalidade |
|---|---:|---|
| [crates/victory-gpu/src/resource.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/resource.rs) | `+57 / -3` | Fix Bug #1 (`use_texture_pool` com `!reserved`) + 2 testes (`reserved_textures_bypass_the_texture_pool` e teste real D3D12 `reserved_texture_is_tiled_even_with_texture_pool_on`) |
| [crates/victory-gpu/src/draw.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/draw.rs) | `+34 / -1` | Fix Bug #2 parte A (`recheck_span` restringe fingerprint ao intervalo visualizado) + teste `recheck_span_clamps_to_viewed_mip_range` |
| [crates/victory-gpu/src/descriptor/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/descriptor/host.rs) | `+35 / -0` | Fix Bug #2 parte B (zera `w.checked` em `later()` e `partly()`) + teste `partly_and_later_clear_stale_recheck_fingerprint` |
| [crates/victory-gpu/src/residency.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/residency.rs) | `+24 / -0` | `HostMemorySnapshot` / `host_memory_snapshot()` reutilizando `GlobalMemoryStatusEx` |
| [crates/victory-gpu/src/host/panel.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host/panel.rs) | `+1 / -1` | Visibilidade `pub(super)` em `process_memory()` para reuso em `host.rs` |
| [crates/victory-gpu/src/pool.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/pool.rs) | `+45 / -0` | `PoolSummary` / `summaries()` + asserções no teste `the_census_counts_what_is_free_resting_and_how_full_blocks_are` |
| [crates/victory-gpu/src/host.rs](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/crates/victory-gpu/src/host.rs) | `+45 / -1` | Emissão a cada 5 s de `host memory` e `pool state` reutilizando única consulta DXGI `video_memory()` |
| [docs/optimization/ETAPA-01-DIAGNOSTICO.md](file:///C:/Users/Enthony/Documents/GitHub/VIctory-NVIDIA/docs/optimization/ETAPA-01-DIAGNOSTICO.md) | *(novo)* | Relatório técnico completo da Etapa 01 |

**Arquivos locais preexistentes preservados intactos:** `Play-RTX3050.cmd` e `Play-RTX3050-NoDLSS.cmd` (não modificados, não commitados). Branch `main` inalterada.

---

## 10. Testes Automatizados Executados

Todos os comandos abaixo foram executados localmente na máquina-alvo (Windows 11 + RTX 3050 Laptop, Rust/Cargo):

| Comando | Resultado | Detalhes verificados |
|---|---|---|
| `cargo test -p victory-gpu --lib` | **PASSOU** | `457 passed; 0 failed; 36 ignored` (12,72 s). Inclui os 5 testes novos/estendidos, inclusive o teste D3D12 real na RTX 3050 (`reserved_texture_is_tiled_even_with_texture_pool_on`). |
| `cargo test -p victory-gpu --lib --features diagnostics` | **PASSOU** *(com nota)* | `509 passed` em paralelo; o 1 teste preexistente sensível a carga de CPU (`timeline::report::tests::real_waits_are_recorded_with_who_ended_them`) passou em `0,30 s` com `--test-threads=1` (`510/510` ok). |
| `cargo clippy -p victory-gpu --all-targets` | **PASSOU** | **0 avisos** nos 7 arquivos modificados (apenas 1 aviso preexistente em arquivo não modificado: `shadow.rs:1708`). |
| `cargo test --workspace` | **PASSOU** | **`1.129 passed; 0 failed; 49 ignored`** em todos os 12 crates/targets (`victory` 26+2, `victory-core` 16, `victory-formats` 46, `victory-game` 3, `victory-gpu` 457, `victory-hle` 188+1, `victory-loader` 45+2+1, `victory-pe` 36, `victory-pipeline` 7, `victory-shader` 293, `xtask` 6). |
| `cargo xtask policy` | **PASSOU** | `asset policy: 296 files ok` antes do relatório (e revalidado após criar `docs/optimization/ETAPA-01-DIAGNOSTICO.md`). |
| `cargo check --release -p victory` | **PASSOU** | Compilação release sem erros (`Finished release profile [optimized + debuginfo] in 25.44s`). |

> [!NOTE]
> **Transparência sobre flutuação em testes preexistentes paralelos:** Durante uma rodada intermediária em paralelo, `watch::tests::what_the_kernel_writes_through_is_not_guarded_for_another_view` falhou uma vez (e passou tanto isolado `--test-threads=1` quanto nas duas rodadas completas seguintes de `victory-gpu --lib` e `--workspace`), assim como `timeline::report::tests::real_waits_are_recorded_with_who_ended_them` sob contenção de CPU em `--features diagnostics` (passou imediatamente em `--test-threads=1`). Nenhum dos dois arquivos foi alterado nesta etapa.

**Novos/estendidos testes de regressão adicionados nesta etapa (todos passando):**
1. `resource::tests::reserved_textures_bypass_the_texture_pool` (puro — garante `!reserved` no roteamento do pool).
2. `resource::tests::reserved_texture_is_tiled_even_with_texture_pool_on` (integração D3D12 real na RTX 3050 — verifica `GetResourceTiling` retornando `total > 0` com `VICTORY_TEXTURE_POOL=1`).
3. `draw::tests::recheck_span_clamps_to_viewed_mip_range` (puro — garante que `recheck_span` recorta ao intervalo visualizado quando `first_level > 0`).
4. `descriptor::host::tests::partly_and_later_clear_stale_recheck_fingerprint` (puro — garante que `partly()` e `later()` limpam `w.checked`).
5. `pool::tests::the_census_counts_what_is_free_resting_and_how_full_blocks_are` (estendido — valida `PoolSummary::from_census` para `held`, `free`, `ranges`, `largest`, `wide`, `resting` e `empty`).

---

## 11. Limitações Remanescentes

1. **Validação A/B interativa pendente no título real:** Os ganhos de estabilidade, completude visual, redução de VRAM/RAM e comportamento de frame time pós-fix precisam ser confirmados executando a matriz da Seção 7.3 no Nitro V15.
2. **Gargalo principal de FPS (`victory-submit` `91–93,3 ms`) ainda intacto por design:** A Etapa 01 priorizou corretude e estabilidade; otimizações estruturais nos refreshes, snapshots e tradução de command lists ficam para a Etapa 02.
3. **`VICTORY_SLOT_EVICT=1` não cobre texturas bindless (`picked by index`):** Hoje evicta apenas slots observados em descriptor tables; em cenas muito longas em GPUs de 6 GiB, texturas bindless antigas continuarão retidas até o título remapear/liberar suas páginas ou até ser desenhada uma política segura de eviction/demotion de mips na Etapa 02.
4. **`VICTORY_ALLOCATOR_TRIM=1` com período fixo de 30 s:** Sob picos rápidos de RAM nos primeiros 10–15 s de carregamento de mundo em hosts de 16 GiB, o trim pode disparar tarde demais.
5. **Contabilidade `placed_bytes_from` com `LEVELS_ON_DEMAND=1`:** Embora `tiles` economize gigabytes de VRAM real, vale auditar na Etapa 02 se alguma heurística de `room()` ou `staging_budget` superestima ou subestima o custo de texturas `Tiled` quando milhares de slots são admitidos.
6. **Contenção de threads na CPU híbrida 4P+4E:** `VICTORY_THIN_THREADS=8` + `12` workers de `dstorage` + `4` `victory-wide` + `3` `victory-land` + `6` `pipeline` workers permanecem com seus padrões originais até a medição A/B (AB-5 e AB-6).

---

## 12. Recomendações para a Etapa 02

Priorizadas pelo impacto esperado rumo à meta de longo prazo (**30 FPS reais e estáveis sem Frame Generation**, preservando fidelidade visual):

1. **Passo 0 da Etapa 02 — Executar a matriz A/B (B0 + AB-1..AB-7) no Nitro V15:** Recompilar `target/release/victory.exe`, coletar os novos logs com `host memory` e `pool state`, confirmar eliminação do bloqueio de `81,6%` das texturas, dos reenvios `first_level=3` e do congelamento de 30 s, e estabelecer a nova baseline estável pós-fix.
2. **Atacar o maior gargalo de CPU (`victory-submit` `91–93 ms/frame` → meta `< 25 ms`):**
   - **Refreshes sem cópia (`4.810` de `5.944` ops/frame, `32,2–48,6 ms`):** Investigar por que `81%` das operações de refresh enfileiradas nos 33–42 flushes por frame não têm nada a copiar — introduzir deduplicação por frame/geração de write-watch ou skip rápido antes do dispatch multi-thread para evitar o custo de `5.944` lookups/locks por frame.
   - **Contenção no `submission lock` (`5,1–12,7 ms/frame`) e `TextureQueue lock` (`266 ms / 5 s`):** Reduzir trabalho feito sob lock (especialmente anotações de registros que causaram `204 ms` de espera em 5 s).
3. **Reduzir comparações/snapshots de buffers na CPU (`86,2–93,2 MiB/frame`, `72,9–78,6 MiB` em `>= 1 MiB`):**
   - Agora que `tiles` libera `~3–3,8 GiB` de VRAM na RTX 3050 6GB, testar `VICTORY_CARD_BUFFERS_MIN_MB=1` (ou ajuste de `VICTORY_CARD_BUFFERS_MB`) para mover os `~75 MiB/frame` de buffers grandes (`>= 1 MiB`) do snapshot/compare em CPU para compare em GPU, aliviando tanto `victory-submit` quanto `land.rs` (`7,5–8,4 ms`) e banda de RAM.
4. **Calibrar concorrência para CPUs híbridas de 4P+4E / 12 threads:**
   - Avaliar `VICTORY_THIN_THREADS` (4 ou 6 em vez de 8) e `VICTORY_DSTORAGE_WORKERS` sob carga real de gameplay, além de revisar `pipeline/make.rs` (`worker_count_for` para `limited_host_ram()` hoje usa `3/4`, maior que `2/3` em 8–10 threads).
5. **Endurecer o gerenciamento de RAM para sistemas de 16 GiB:**
   - Disparar `ALLOCATOR_TRIM` de forma reativa quando `residency::pressured()` entra em pressão (não esperar 30 s fixos).
   - Revisar `VICTORY_CARD_ROOM_FOR_TARGETS_MB` (timer de 20 s de `settle` reiniciado por crescimento de `85 MiB` bloqueou texturas desnecessariamente) e avaliar eviction/demotion de mips mais altos em texturas `Tiled` ociosas sob pressão de VRAM/RAM.
6. **Otimizar varredura de descriptor heaps (`16,9–23,7 ms/frame`, `553k–573k` slots/frame):**
   - Investigar granularidade de dirty-tracking por sub-bloco dentro das `368–387` páginas alteradas para reduzir comparações redundantes dos `~560.000` slots inalterados por frame.

---
*Fim da Etapa 01. Aguardando validação e aprovação antes de iniciar a Etapa 02.*
