# ETAPA 00 — Criação e Estruturação do VIctory-Lite

**Data:** 2026-11-28  
**Branch de trabalho:** `feat/project-setup` (criada a partir de `develop`, baseada em `main` @ `63b902f`)  
**Objetivo:** Estruturar o repositório independente **VIctory-Lite**, preservando integralmente o histórico Git, a licença `GPL-3.0-or-later`, a autoria/créditos do upstream e todo o trabalho local preexistente (incluindo as alterações não commitadas da Etapa 01 e os launchers locais).

---

## 1. URL do Novo Repositório

- **Novo repositório independente:** `https://github.com/enthonyaraujo/VIctory-Lite`
- **Descrição definida:** `A lightweight VIctory variant focused on performance and memory efficiency for mid-range PCs.` *(Nota: como o CLI `gh` não está instalado nesta máquina, o repositório já existente em `enthonyaraujo/VIctory-Lite` foi utilizado diretamente; recomenda-se confirmar/ajustar a descrição e visibilidade pública na aba Settings do GitHub se ainda não preenchidas.)*

---

## 2. Commit Utilizado como Base

- **Hash completo:** `63b902fe1720a5188ee79d94a88c8de0470f6349`
- **Autor / Data:** `trustno1-coder <361337194+trustno1-coder@users.noreply.github.com>` — `2026-11-27 19:51:18 -0800`
- **Mensagem:** `Series S picture row in F1 down to 540p, memory stack on by default`
- **Submódulos / Git LFS / Tags:** Nenhum `.gitmodules`, nenhum arquivo rastreado por Git LFS, nenhuma tag preexistente.
- **Licença original confirmada:** `GPL-3.0-or-later` (`LICENSE` + `Cargo.toml` + `docs/asset-policy.md`).
- **Arquivos sensíveis / proprietários rastreados:** Nenhum (`cargo xtask policy` aprovado).

---

## 3. Preservação do Histórico e do Trabalho Local Preexistente

- **Histórico Git:** `main` (`63b902f`) e `develop` (`63b902f`) foram enviados para `origin` (`VIctory-Lite`) sem `git push --force`, sem reescrita de histórico e sem commit inicial artificial.
- **Preservação integral da Etapa 01:** Todo o trabalho da Etapa 01 (os 7 arquivos modificados em `crates/victory-gpu/src/` com as correções mínimas e telemetria leve + o relatório `docs/optimization/ETAPA-01-DIAGNOSTICO.md`) foi preservado sem perda nem mistura com a Etapa 00 em:
  - Branch local: `feat/low-spec-diagnostics` (`63b902f`)
  - Stash dedicado: `stash@{0}: On feat/low-spec-diagnostics: etapa-01-wip-preserved`
  - **Recuperação garantida:** Após aprovar/concluir a Etapa 00, basta executar `git checkout feat/low-spec-diagnostics && git stash pop` para restaurar integralmente todos os arquivos, testes e o relatório da Etapa 01.
  - **Estado da Etapa 01:** Aprovada tecnicamente para revisão, com **validação interativa pendente** (não declarada estabilizada antes dos testes em execução real).
- **Launchers locais preservados:** `Play-RTX3050.cmd` e `Play-RTX3050-NoDLSS.cmd` mantidos intactos no diretório local (não versionados).
- **Fork antigo preservado:** `old-fork` (`https://github.com/enthonyaraujo/VIctory-NVIDIA.git`) mantido intacto e não excluído.

---

## 4. Remotes Configurados

| Remote | URL | Função |
|---|---|---|
| `origin` | `https://github.com/enthonyaraujo/VIctory-Lite.git` | Repositório principal independente do VIctory-Lite |
| `upstream` | `https://github.com/trustno1-coder/VIctory-NVIDIA.git` | Base upstream para acompanhamento e sincronização |
| `old-fork` | `https://github.com/enthonyaraujo/VIctory-NVIDIA.git` | Fork antigo preservado temporariamente por segurança |

---

## 5. Branches Criadas e Fluxo Estabelecido

| Branch | Estado | Base / Tracking | Finalidade |
|---|---|---|---|
| `main` | Enviada a `origin/main` | `63b902f` | Versões estáveis |
| `develop` | Criada e enviada a `origin/develop` | `63b902f` | Integração das etapas de desenvolvimento |
| `feat/project-setup` | Criada localmente (ativa) | `develop` (`63b902f`) | Configuração inicial do VIctory-Lite (sem merge/commit automático) |
| `feat/low-spec-diagnostics` | Preservada localmente | `63b902f` + `stash@{0}` | Trabalho preservado da Etapa 01 |

---

## 6. Arquivos Modificados (Identidade e CI)

Nenhuma lógica de renderização, crate interno (`victory-*`), variável de ambiente (`VICTORY_*`) ou arquivo proprietário foi alterado.

| Arquivo | Alteração realizada |
|---|---|
| `README.md` | Reescrito em inglês para apresentar o **VIctory-Lite** (objetivo, público-alvo, hardware de referência Nitro V15 / RTX 3050 6 GB / 16 GB RAM, estado experimental, meta de 30 FPS reais sem Frame Generation, instruções de build, limitações conhecidas, licença `GPL-3.0-or-later`, créditos completos a `VIctory-NVIDIA`, `foxhound`, `VIctory` e contribuidores, relação com o upstream). |
| `.github/workflows/ci.yml` | Adicionada a branch `develop` ao gatilho `push.branches: [main, develop]`. |

---

## 7. Documentação Criada

| Documento | Finalidade |
|---|---|
| `docs/ROADMAP.md` | Estratégia de desenvolvimento estruturada nas 9 etapas (Etapa 00 até Etapa 08). |
| `docs/optimization/ETAPA-00-SETUP.md` | Este relatório técnico da configuração inicial. |

*(Toda a documentação técnica original relevante em `docs/` foi integralmente preservada: `architecture.md`, `README-foxhound.md`, `findings.md`, `windows-memory.md`, `dlss.md`, `asset-policy.md`, `fork-ray-tracing.md`, `linux-proton.md`.)*

---

## 8. Auditoria dos Workflows do GitHub Actions

| Workflow | Gatilhos | Permissões | Secrets / Releases / Downloads | Situação |
|---|---|---|---|---|
| `.github/workflows/ci.yml` | `pull_request`, `push` (`main`, `develop`) | `contents: read` | Nenhum secret; **nenhuma publicação automática de release**; apenas `rustup`, `Swatinem/rust-cache@v2`, `cargo clippy --locked -D warnings` e `cargo test --workspace --locked` (inclui `xtask` asset policy). | **Auditado e seguro** |
| `.github/workflows/needs-logs.yml` | `issues: [opened]` | `issues: write` | Nenhum secret além do `GITHUB_TOKEN` padrão; usa `context.repo.owner` / `context.repo.repo` dinamicamente (sem referências hardcoded ao repositório original); solicita logs em novas issues. | **Auditado e seguro** |

---

## 9. Resultados das Validações (Seção 12)

Executadas na branch `feat/project-setup` (Windows 11, Acer Nitro V15):

| Verificação | Resultado | Detalhes reais |
|---|---|---|
| `cargo check --workspace` | **PASSOU** (exit 0) | `Finished dev profile [unoptimized + debuginfo] target(s) in 26.20s` |
| `cargo fmt --all -- --check` | **FALHOU** (exit 1 — preexistente) | Diferenças de formatação preexistentes no código upstream (nenhum arquivo `.rs` foi modificado na Etapa 00; não reformatamos o código upstream para evitar diff ruidoso). |
| `cargo clippy -p victory --all-targets` | **PASSOU** (exit 0) | `Finished dev profile` em `19.82s` (0 erros; apenas aviso preexistente em `victory-hle`). |
| `cargo test -p victory -p xtask` | **PASSOU** (exit 0) | `34 passed; 0 failed` (`victory` 26 + `census` 2 + `xtask` 6, incluindo `policy::tests::repository_passes_policy`). |
| `cargo xtask policy` | **PASSOU** (exit 0) | `asset policy: 297 files ok` (revalidado após criar este relatório). |
| `cargo build --release -p victory` | **PASSOU** (exit 0) | `Finished release profile [optimized + debuginfo] target(s) in 1m 22s`. |

---

## 10. Pendências e Limitações

1. **Renomeação do diretório local (`VIctory-NVIDIA` → `VIctory-Lite`):** Não executada automaticamente porque o diretório `C:\Users\Enthony\Documents\GitHub\VIctory-NVIDIA` é o workspace ativo aberto pela sessão atual (renomeá-lo em uso causa bloqueio do sistema/IDE). **Ação segura recomendada após fechar o editor/terminal nesta pasta:**
   ```powershell
   Rename-Item "C:\Users\Enthony\Documents\GitHub\VIctory-NVIDIA" "VIctory-Lite"
   ```
   - Os launchers locais (`Play-RTX3050.cmd`, `Play-RTX3050-NoDLSS.cmd`) usam `%~dp0` (caminhos relativos) e continuarão funcionando automaticamente após a renomeação.
   - Em `%LOCALAPPDATA%\victory\victory-settings.txt`, caso exista `VICTORY_MENU_PLAY=...VIctory-NVIDIA...`, basta atualizar o caminho para `VIctory-Lite` (ou deixar o próximo start via `victory.exe` sobrescrevê-lo).
2. **Descrição do repositório no GitHub:** Como o `gh` CLI não está instalado localmente, confirmar na interface web de `https://github.com/enthonyaraujo/VIctory-Lite` que a descrição está definida como: `A lightweight VIctory variant focused on performance and memory efficiency for mid-range PCs.`
3. **Commit/merge pendente de aprovação:** As alterações em `feat/project-setup` não foram commitadas, enviadas nem mescladas em `develop`/`main`, aguardando sua autorização explícita.
4. **Etapa 01 preservada:** Permanece em `stash@{0}` na branch `feat/low-spec-diagnostics`, com validação interativa pendente.

---

## 11. Prontidão para a Etapa 01

O repositório **VIctory-Lite** está estruturado, com histórico Git e licenciamento integralmente preservados, remotes e branches configurados, workflows auditados, build release validado e trabalho da Etapa 01 preservado sem perdas — **pronto para revisão e aprovação** antes de realizar o commit da Etapa 00 e retomar/validar a Etapa 01.
