# Etapa 06.2 — Residência, paginação e stalls D3D12

## Baseline e evidência interativa

A implementação parte de `50738d5` na `main`. O executável da Etapa 06.1 foi preservado em `target/stage062/victory-stage061.exe`, SHA-256 `D839017621AED17D182F97EFDA6EF3865582B1FB0FBFECE4987ADEFDC2E8DCA6`. Os launchers locais conservaram seus hashes.

O parser percorreu as 19.990 linhas do arquivo original `victory-nvidia-play-20261201-214806-8928.log` em `%LOCALAPPDATA%\victory\logs`, SHA-256 `99BA923F0A6F6CB9610A57659097903BEA54705A2AC5DBE61DD57E162CF81A94`. O log registra aposentadoria da Etapa 06.1, perfil convencional, 8 workers THIN, `VICTORY_RESIDENCY=0` e `VICTORY_ADAPTIVE_MEMORY=0`. A execução anterior é a do log `20261201-202742-10400`, anterior à correção da Etapa 06.1. As execuções são observacionais. Não há replay de cena pareado ou SHA do executável embutido nos logs.

| Métrica histórica | Anterior, antes da 06.1 | Após a 06.1 |
|---|---:|---:|
| FPS médio com pelo menos 1.000 draws/frame | 6,70 (19 janelas) | 9,15 (24 janelas), intervalo 4,7–12,7 |
| Maior frame | 7.722,3 ms | 3.074,4 ms |
| Preparação CPU e THIN acumulado, medianas nas janelas 3D | 65,4 / 501,5 ms/frame | 40,65 / 444,45 ms/frame |
| RAM disponível na primeira amostra / mínimo | 1.835 / 186 MiB | 7.683 / 254 MiB |
| Commit disponível na primeira amostra / mínimo | 6.154 / 682 MiB | 9.863 / 369 MiB |
| Working set / private bytes, picos | 10.640 / 18.554 MiB | 11.871 / 18.131 MiB |
| DXGI local / não local, picos amostrados | 4.585 / 6.672 MiB | 4.536 / 6.562 MiB |
| Backing de staging / quarentena, picos | 1.280 / 1.212 MiB | 1.600 / 1.513 MiB |
| Chamadas, tempo total e maior `MakeResident` | 61.000 / 52,95 s / 731,0 ms | 93.000 / 75,90 s / 354,4 ms |
| Chamadas de `MakeResident` por frame observado | ~19,1 (3.200 frames) | ~22,2 (4.182 frames) |
| Tempo cumulativo de `MakeResident` por frame observado | ~16,5 ms | ~18,2 ms |
| `mapped()`, flushes / tempo cumulativo / maior | 53.600 / 15,52 s / 36,2 ms | 81.800 / 24,32 s / 21,7 ms |

As razões por frame usam somas das janelas de frame e os últimos agregados cumulativos disponíveis, cujos limites temporais são ligeiramente diferentes. São médias de trabalho concorrente por frame da sessão, sem equivalência direta ao tempo crítico de um frame. A mediana dos limites das faixas P50/P95/P99 de `MakeResident` foi 511/4.095/8.191 µs em ambas as sessões. Uma mensagem de Streamline sobre `presentCommon()` aparece em ambas.

O pico de quarentena foi às **21:48:58,789 UTC**. Os 25 blocos somavam 1.600 MiB, dos quais 22 MiB estavam ocupados, 64 MiB livres e 1.513 MiB em descanso, com arredondamento por campo. Houve 5.000 uploads antecipados e 356 MiB de origem no último marco registrado antes desse pico. São amostras acumuladas de bytes de origem que não permitem atribuir o backing em descanso a uma fila específica. Às **21:50:55,361** o censo de aposentadoria tinha 236.857 entradas, todas em lag ou além da conclusão. O maior número *elegível* em outra janela foi 11.204, com idade superior por bucket de 313 ms. A última amostra tinha 14.114 entradas, zero elegíveis. A etapa anterior já mostrou por que referências aposentadas e parcelas devolvidas em quarentena têm de ser medidas separadamente.

## Auditoria dos caminhos

| Caminho | Propriedade, espera e decisão |
|---|---|
| `host::resident`, buffers shared, UAV e GPU_UPLOAD | Um `MakeResident` síncrono após `CREATE_NOT_RESIDENT` no objeto novo. Shared é backing L0, UAV é local e GPU_UPLOAD é CPU-visible quando suportado. Conservam `mapped()` antes de entregar o buffer. |
| `host::try_upload_buffer`, scratch, staging dedicado ou blocos de staging | São buffers committed de upload L0 usados como origem de cópia ou dados temporários. A criação e mapeamento acontecem antes de publicação. A via experimental cria residente e entrega o buffer após sucesso de `Map`. |
| `host::read_back_buffer`, scratch e mirrors | Readbacks têm residência inicial padrão e só são lidos após conclusão apropriada. Scratch ocioso pertence aos pools das listas. Mirrors e snapshots ativos participam da coerência CPU/GPU e não são reaproveitados pela política de staging. |
| `pool::texture`, `resource::host_texture_as` e `tiles.rs` | Placed toma parcela do heap de 64 MiB, com residência no heap. Committed possui backing próprio. Reserved depende dos tile heaps e dos mapeamentos de tiles. A Etapa 06.2 mantém o flush de mapeamento e a lógica de tiles. |
| `host::mapped` | Ticket coalescido da Etapa 05 cobre o flush numa fila de cópia e sua fence. Histogramas existentes distinguem mutex, trabalho sob lock e fence, que são tempos aninhados. |
| `texture/ahead.rs` e submissão gráfica | Jobs próprios retêm a parcela e a cópia até a fence da fila COPY. Listas gráficas e preludes também podem possuir o staging e seguem seus caminhos de conclusão. Os resultados de um COPY falho deixam de ser publicados. |
| `host/retirement.rs` e `pool.rs` | Aposentadoria protege referências por marca de submissão e lag. O pool contabiliza ocupado, livre e quarentena após a devolução. A liberação de um bloco vazio remove backing da camada. Páginas que o driver mantém ficam fora da atribuição. |
| `EnqueueMakeResident` e `Evict` | `EnqueueMakeResident` ocorre num teste ignorado de `indirect.rs`. O runtime auditado usa criação inicial ou `MakeResident`. A auditoria encontrou zero chamadas explícitas de `Evict` no runtime. |

O número elevado de chamadas é compatível com muitas criações que pedem residência uma vez, sem evidência de readmissão duplicada do mesmo objeto. Mapas de ponteiros adicionariam riscos de reuso de identidade e necessidade de rastrear a contagem de residência. Agrupar objetos publicados por caminhos diferentes exigiria coordenar as fences e atomicidade de publicação. A melhoria aqui elimina a segunda operação explícita apenas para UPLOAD privado, com o custo de residência agora incluído em criação. A sessão publicou 6.745 uploads prontos, cerca de 7,3% da ordem de grandeza das chamadas de residência. A mudança nesse caminho, isoladamente, não explica o restante do total. [Residência inicial e contagem de MakeResident](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-makeresident).

Às 21:48:15,736, a reserva antecipada já tinha criado 4.096 buffers de 64 KiB shared e outros 4.096 locais, 256 MiB nominais por segmento, com zero retiradas até então. São objetos distintos. As duas vias chamam `MakeResident` durante a criação e passam por `mapped()`, que pode compartilhar o flush entre chamadas simultâneas. O perfil da Etapa 06 controla esse estoque quando ativado. O log anterior à instrumentação por origem não permite normalizar a duração por byte ou contar omissões e coalescing por tipo de backing.

O pico DXGI não local é uso atribuído ao processo, com origem no título, camada e driver. Working set mede páginas fisicamente presentes do processo e private bytes mede commit privado. O commit do sistema tem escopo independente. Payload de staging, tamanho dos mirrors, backing de pools e uso não local são medidas sobrepostas. O total real de I/O de paginação e o custo interno de WDDM não podem ser inferidos das chamadas bloqueantes.

## Implementação e segurança

- `VICTORY_RESIDENCY=1` habilita criação residente de UPLOAD e devolução antecipada estrita. `VICTORY_ADAPTIVE_MEMORY` é independente. Ambas as variáveis continuam desativadas por padrão. O limite proporcional de estoque, histerese e prioridade do caminho obrigatório da Etapa 06 continuam em uso.
- O worker de upload compara a fence concluída com o valor sinalizado e rejeita `u64::MAX` por remoção de dispositivo. Falha terminal impede publicar os descritores e liberar jobs como se o GPU tivesse terminado. Se uma cópia gráfica ou prelude puder usar o staging, o marcador muda irreversivelmente para quarentena tradicional. Reúso antecipado exige último `Arc` e estado de COPY exclusivo concluído. Entradas desconhecidas, uso gráfico e parcelas sem prova continuam com `REST=2.500 ms`. O lag de aposentadoria permanece.
- Dois caminhos de depth twins agora verificam o erro de residência antes de entregar a cópia ao chamador. A via de recuperação de alocação das Etapas 02 e 06 permanece aplicável a upload e readback. Não há alteração de cap global, arquivo de paginação, tiles, qualidade ou política de publicação após sucesso.
- O teste concorrente confirma que a conclusão de COPY não sobrescreve o marcador de uso gráfico. O teste de pool confirma que a parcela provada volta a ser utilizável e a vizinha que aguarda o intervalo só volta no prazo normal. A limpeza de bytes antigos para novo proprietário continua no caminho usual de `pool::staging`.

## Telemetria

`residency telemetry (5s)` adiciona `residency_calls_bytes` como pares de chamadas e bytes solicitados na ordem upload, shared, card, textura committed e heap de textura. Bytes de texturas committed ficam indisponíveis nesse evento para evitar uma consulta de layout por objeto. `upload_created_resident_calls_bytes` mede criação/mapeamento concluído pelo caminho implícito. Somar as categorias de chamadas explícitas dá o volume de tentativas de residência no período. Elas correspondem a objetos novos nos call sites auditados, sem um contador global de identidades. As janelas de frame existentes permitem normalizar o volume na análise.

`staging_fence_recycled_calls_bytes` mede parcelas e bytes devolvidos à lista livre sem passar pela quarentena. `staging_pool_reuses_growth` diferencia parcelas entregues a partir do backing existente e parcelas que exigiram um bloco novo. Ambos são deltas por janela. Tamanho recuperável no pool e backing efetivamente removido são diferentes, medidos com o censo e os contadores de blocos liberados das etapas anteriores. `retirement telemetry` preserva as classes por lag/fence, idade e bytes de staging localmente atribuíveis. Os histogramas de residência e espera mantêm os limites superiores logarítmicos em µs.

## Validação controlada

A executa o código de `50738d5`, arquivado em `target`, acrescido apenas do fixture de testes. B, C, D e E executam o candidato com os pares `Adaptive/Residency` 0/0, 1/0, 0/1 e 1/1. O fixture injeta pressão fixa, variável e rajadas com relógio simulado de 250 ms. A fila COPY, os buffers, as fences, a criação/mapeamento e o readback são D3D12 reais. Os casos começam com um bloco seguro para reúso. O coletor externo exige GPU ociosa e acompanha uso/budget DXGI, RAM, commit e conclusão sob os limites de segurança da Etapa 06.1.

As dez passagens terminaram na RTX 3050 em ordem A–B–C–D–E–E–D–C–B–A, com 80 rodadas medidas por cenário e 7.680 cópias verificadas incluindo aquecimento e recuperação. Foram 30 MiB de readback, com zero divergências. Os mínimos de RAM e commit no comparador foram 5.583 e 12.842 MiB. Os picos amostrados de uso não local foram 285 MiB nas duas passagens de A e 93 MiB em D/E. A amostragem externa de 25 ms pode perder picos curtos. O pico de uso local foi 12 MiB nos cinco perfis. Nenhum limite de interrupção foi acionado.

| Perfil | Pico backing / quarentena, fixa e variável | Pico backing / quarentena, rajada | Blocos novos por passagem | Tempo médio de criação e Map por bloco de 64 MiB |
|---|---:|---:|---:|---:|
| A — Etapa 06.1, 0/0 | 128 / 120 MiB | 256 / 240 MiB | 8 | 4,49 ms |
| B — Etapa 06.2, 0/0 | 128 / 120 MiB | 256 / 240 MiB | 8 | 3,58 ms |
| C — Etapa 06.2, 1/0 | 128 / 120 MiB | 256 / 240 MiB | 8 | 3,18 ms |
| D — Etapa 06.2, 0/1 | 64 / 0 MiB | 64 / 0 MiB | 3 | 2,95 ms |
| E — Etapa 06.2, 1/1 | 64 / 0 MiB | 64 / 0 MiB | 3 | 2,82 ms |

Com `VICTORY_WAIT_RESIDENT=1` usado no teste, o caminho de criação implica oito chamadas explícitas de `MakeResident` para UPLOAD por passagem em A–C e zero em D/E. A média acima inclui o custo de residência, que em D/E acontece na criação. São 16 blocos medidos por perfil em A–C e seis em D/E. A redução de backing foi de 50% nos casos fixo/variável e 75% na rajada de COPY exclusivo. Não mede o quanto da quarentena do título era elegível. Todos os perfis admitiram os pedidos. A rajada teve 1.250 ms de espera máxima **simulada** em todos os perfis, pelo limite de quatro cópias por rodada. O teste parte de backing existente e não demonstra admissão sem espaço seguro.

Tempo de parede P50/P95/P99 de rodada, em µs. Cada célula traz as duas passagens em ordem. Inclui alocador, submissão COPY, espera de fence e readback.

| Perfil | Fixa | Variável | Rajada |
|---|---|---|---|
| A | 38/45/83 · 39/71/234 | 39/70/100 · 39/46/72 | 42/53/76 · 43/99/124 |
| B | 38/70/92 · 45/86/128 | 37/57/108 · 42/95/157 | 41/72/85 · 49/83/130 |
| C | 49/77/129 · 39/55/177 | 44/75/97 · 39/53/101 | 51/90/107 · 44/107/135 |
| D | 42/67/98 · 38/49/69 | 43/104/125 · 43/90/155 | 44/61/80 · 42/67/133 |
| E | 37/41/90 · 38/51/103 | 38/57/144 · 39/49/87 | 41/53/89 · 42/51/65 |

O P95 da pressão variável subiu nas duas passagens de D em relação a A. As demais caudas variaram entre réplicas. A meta de redução geral de P95/P99 permanece em aberto. A variante E passou o teste de depth bounds pixel a pixel. O teste anterior de integridade da Etapa 05 passou em D e recusou E na asserção que exige a configuração adaptativa desligada, antes de comparar dados. Em E, a matriz verificou o readback byte a byte e o teste de depth bounds verificou os pixels.

O WPR detectou os perfis GPU e GeneralProfile, mas a coleta ETW retornou `0xc5585011` ao tentar habilitar a política de profiling da sessão. A atribuição entre paging, driver, locks e fences usa as medições disponíveis na camada. A validação de hard faults e eventos VidMm e a comparação interativa com FPS e percentis reais continuam pendentes.

Para reprodução, usar o fixture `stage062_staging_release_benchmark --ignored --nocapture --test-threads=1` após build de teste release. O wrapper com sentinela e a saída bruta estão em `target/stage062/compare.py` e `target/stage062/comparison.log`. O teste release de A, com o fixture adaptado para usar a devolução convencional, tem SHA-256 `C4B3D0A5D697EE179AF4BFE03261C846948A40DAE0A32C7D360B6F103DBB5263`.

## Build e validação automatizada

O release `target/release/victory.exe` tem 11.725.824 bytes e SHA-256 **`7BC90FA96430B3BFCA95A655DE1CB0D83AF214922D6F3E843D995B57D369E846`**. O teste release do candidato tem SHA-256 `4F5729C0A42B25F8716FB65EEE355D044E854E23731B530E35E8C29514F3AE17`.

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | OK |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 521 passaram, 0 falharam, 46 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 574 passaram, 0 falharam, 46 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.193 passaram, 0 falharam, 59 ignorados |
| `cargo clippy -p victory-gpu --all-targets` | OK, zero avisos |
| `cargo xtask policy` | OK, 314 arquivos |
| `cargo build --release -p victory` | OK |

O build release registrou um aviso `linker_messages` da saída do MSVC ao criar `.lib` e `.exp`. O workspace registrou dois avisos da mesma classe. Os logs de validação estão em `target/stage062`.
