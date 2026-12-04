# Mnemosyne

> AI가 편집하는 마크다운의 무결성 인프라 — spec, 코드 인용, 그리고 (장기적으로) 서사 매체.
> [English README](README.md)

AI 에이전트가 마크다운을 직접 편집할 때 컴파일러가 잡아내지 못하는 세
가지 실패 모드가 생긴다:

- `§3` 을 고치려는 정규식이 코드 펜스 안에서 잘못 매치되어 무관한
  예시를 망가뜨린다.
- 헤딩 이름 변경 한 번이 다른 문서들에 흩어진 200개의 cross-ref를
  조용히 무효화한다.
- "개선" 한 줄이 frozen ledger 항목을 다시 써서, *왜* 시스템이 이런
  모양인지 설명하던 결정 히스토리가 사라진다.

이 위험은 *코드베이스가 spec을 인용하는 순간 바깥으로 확장된다*. `//
Round 254 의 근거 참조` 같은 주석은 load-bearing 문서다 — Round 254 가
이름이 바뀌거나, 삭제되거나, Superseded 되는 순간 그 주석은 거짓이 되고
`git blame` 은 영원히 잘못된 근거를 추적한다. 서사 문서도 마찬가지다 —
캐릭터 바이블에서 2장의 눈 색깔 메모가 15장과 모순되는 것은 같은 종류의
무결성 파괴, 단지 매체가 다를 뿐이다.

**Mnemosyne는 이 취약한 표면들을 typed, 양방향 무결성 스택으로 대체한다.**

- **atomic store** (`docs/.atomic/workspace.atomic.json`) 가 단일, 직접
  검증되는 source of truth — 타입드 레코드 (Section / ChangelogEntry /
  FrozenList / CrossRef) + append-only 감사 의미.
- 사람은 디자인 히스토리를 `mnemosyne-cli query` 로 읽는다. spec 내용의
  SSOT 는 커밋된 **EPUB** (normative_excerpt 텍스트는 그 EPUB의
  재검증된 투영). markdown-render 모델(옛 `GENERATED.md`)은 Round 400 에서
  제거됨. AI는 typed primitive 로 쓴다.
- 모든 mutation 은 typed primitive 통과 — 저장 전에 atomic 불변식
  (cross-ref orphan reject, append-only / frozen-ledger) 강제.
- **spec id 코드 인용** (`§3`, `Round 254`) 은 커밋 시점에 스캔됨 —
  hallucinated 또는 superseded 참조는 git 히스토리 진입 전 reject.
- **Section ↔ Implementation 바인딩** 으로 각 결정을 어떤 소스 파일이
  소유하는지 기록. spec section 이름이 바뀌거나 superseded 되면, 인용
  중인 코드 위치가 자동으로 surface 된다.

**상태:** Phase 0 hardening. 500+ 테스트 그린. Mnemosyne는 자기 자신을
dogfood — 자체 디자인 히스토리는 atomic store
(`docs/.atomic/workspace.atomic.json`) 에 저장되며, `mnemosyne-cli query`
로 읽는다.

## Mnemosyne 가 실제로 보호하는 것

Mnemosyne는 **세 가지 무결성 경계** 를 강제한다. 각각은 AI 매개 작성이
만드는 버그 클래스이며, 수작업 리뷰가 보통 놓치는 종류다.

### 1. 문서 ↔ 문서 (T1 cross-ref orphan reject)

섹션 간 cross-reference 가 절대 dangling 상태가 되지 않는다. `docs/SPEC.md`
의 `§3` 이 `§42` 를 참조하는데 `§42` 가 doc 내부에도, 기본 cross-doc
target 에도, atomic store 에도 없으면, 그 참조를 도입한 mutation 이
쓰기 시점에 reject 된다. `§3` 이름 변경은 그것을 가리키는 모든 cross_ref 를
원자적으로 자동 갱신한다.

**이게 잡는 것:** "§3 → §4 로 rename 시켰는데 AI 가 regex replace 를
하는 바람에 무관한 문서 8개에 broken ref 가 생겼다."

### 2. 문서 ↔ 히스토리 (T2 frozen-ledger jaccard)

`ChangelogEntry` 가 한 번 커밋되면 그 `sub_bullets` 는 append-only 다.
나중에 frozen 항목에서 bullet 을 *제거하는* mutation 은 jaccard inclusion
체크 (current ⊇ previous) 에서 실패한다. 감사 trail 이 git 히스토리에
의존하지 않고도 *증명 가능하게 immutable* 해진다 (파일 rename / squash-merge /
cherry-pick 은 결정 추적용으로 git 을 일상적으로 깨뜨린다).

**이게 잡는 것:** "AI 가 changelog 표현을 '개선' 했는데 그래서 Round 17
에서 우리가 실제로 뭘 결정했는지 모르겠다."

### 3. 문서 ↔ 코드 (Path B 양방향 binding + code-citation defense)

모든 spec `Section` 은 `implementations = [(file, symbol), ...]` 을 기록할
수 있다 — *그 결정을 소유하는 소스 코드*. `validate-code-refs` 가 설정된
프로덕션 소스 경로를 워크하면서 주석에서 `§<id>` / `Round NNN` 인용을
추출한다. 세 가지 defect 클래스가 reject 된다:

- **`Missing`** — 인용이 atomic store 에 없는 section/entry id 를 참조
  (hallucination).
- **`CitationUnbound`** — 인용이 그 section 의 `implementations` 리스트가
  binding 으로 주장하지 *않는* 파일에 등장. 둘 중 하나가 stale —
  section 의 binding 리스트이거나 그 인용 주석이거나. 어느 쪽이든 실제
  defect, 대칭적으로 surface 된다.
- **`ImplementationMissing`** — Active section 의 `implementations` 가
  비어 있음. "Active" = "이 결정은 코드로 뒷받침된다" 의 의미이므로,
  뒷받침이 기록되지 않은 Active section 은 그 계약을 깬다.

Pre-commit hook 이 셋 모두를 reject gate 로 연결한다. spec section 의
rename 이나 supersede 는 cascade scan 을 트리거하여 모든 인용 중인 코드
위치를 stderr 로 출력 — stale 인용이 즉시 surface 된다.

**이게 잡는 것:** "지난달 Round 254 → Round 256 으로 rename 했는데 AI 가
auth.rs 에 남긴 `// see Round 254` 주석이 6주 동안 어디서도 flag 되지
않았다."

## 구성요소

| 크레이트 | 역할 |
|---|---|
| `mnemosyne-atomic` | atomic store (JSON SSOT) + mutate primitive |
| `mnemosyne-query` | store 위 읽기 투영 (query / report-*) |
| `mnemosyne-validate` | citation / coverage / drift 검증 |
| `mnemosyne-store` | RocksDB CF 레이아웃 (파생 인덱스) |
| `mnemosyne-core` | 타입드 fact 브리지 |
| `mnemosyne-cascade` | Salsa cascade query |
| `mnemosyne-server` | gRPC + 감사 append 표면 |
| `mnemosyne-cli` | 프로덕션 CLI (validate / mutate / query) |
| `mnemosyne-mcp` | AI 클라이언트용 Model Context Protocol 서버 |

## 빠른 시작 (CLI)

```bash
git clone https://github.com/newmassrael/mnemosyne
cd mnemosyne
cargo install --path crates/mnemosyne-cli --force
cargo install --path crates/mnemosyne-mcp --force
```

자기 프로젝트 루트에 `mnemosyne.toml` 작성:

```toml
[workspace]
# root / spec_source 만 — `docs` 와 `default_doc` 은 markdown-doc 모델과 함께
# Round 400 에서 제거됐다. [workspace] 는 deny_unknown_fields 라, 남은 키는
# 조용히 무시되지 않고 load 시점에 fail-loud 한다.

[schema]
changelog_titles = ["Changelog"]
entry_id_prefix = "Round "

[style]
locale = "en"

# 선택 사항 — code-citation defense 활성화. 소스 주석의 §id / Round-N
# 참조가 hallucination 일 때 reject 한다. R306 에서 plugin substrate
# 네임스페이스로 rename — 동작은 변경 없음.
[plugins.set_equality_validator]
paths = ["src/"]
severity_missing = "warn"   # baseline 깨끗해지면 "reject" 로 승격
severity_binding = "warn"
comment_only = true
```

그 다음:

```bash
mnemosyne-cli validate-workspace   # T1 orphan + atomic ledger + style
mnemosyne-cli validate-code-refs   # citation defense ([plugins.set_equality_validator] 설정 시)
```

이 명령들이 baseline을 뽑는다 — T1 orphan 총합, T3/T4 스타일 위반,
atomic ledger sync, 그리고 소스 안의 spec-id
인용 중 해소되지 않는 것. 이 baseline을 기준으로 이후 mutation은
*증분으로* 평가된다.

상세 가이드는 [docs/GETTING_STARTED.md](docs/GETTING_STARTED.md) 와
[docs/SCHEMA_GUIDE.md](docs/SCHEMA_GUIDE.md) 참조.

## AI 에이전트와 함께 쓰기 (MCP)

`mnemosyne-mcp` 는 Model Context Protocol 서버. AI 클라이언트 (Claude Code,
Cursor, Cline, Continue, Copilot Chat 등) 가 stdio로 연결하면 다음을 얻는다:

- **양쪽 절반의 typed tool** — spec 절반(validate / query / Section +
  ChangelogEntry typed-field setter)과 **서사 절반**(frame, branch, entity,
  predicate, fact, disclosure plan + continuity·disclosure 게이트 + fork-tree ·
  playable-world · quest-graph 투영). 각 tool의 인자는 validator 도달 전에
  JSONSchema로 검증됨. **개수를 여기 적지 않는다** — 손으로 관리하는 수치는
  반드시 드리프트한다(이 줄은 실제 70개인 시절에 "16개"라고 적혀 있었다).
  저작 계약은 `describe_schema`, 동사 목록은 `mnemosyne-cli --help`.
- **7개 개념 리소스** — `mnemosyne://concepts/*` URI로 노출. overview /
  atomic-store / frozen-ledger / tier-rules / anti-patterns /
  schema-guide / workflow. AI 클라이언트가 자동 로드하므로 에이전트가
  mutation 전에 Mnemosyne 의미를 내재화한다.

### 프로젝트에 MCP 서버 등록

프로젝트 루트에 `.mcp.json` 작성:

```json
{
  "mcpServers": {
    "mnemosyne": {
      "command": "mnemosyne-mcp",
      "args": ["--workspace", "."]
    }
  }
}
```

AI 클라이언트 재시작. 첫 호출 시 서버 승인 프롬프트가 뜨고, 승인 후에는
별도 셋업 없이 에이전트가 tool 호출과 개념 리소스 읽기를 수행할 수 있다.

### 협업자 온보딩 흐름

이미 `.mcp.json` + `mnemosyne.toml` 이 있는 프로젝트를 동료가 clone 받을 때
필요한 것은 한 번의 설치뿐:

```bash
cargo install --path /path/to/mnemosyne/crates/mnemosyne-cli --force
cargo install --path /path/to/mnemosyne/crates/mnemosyne-mcp --force
```

다음에 AI 클라이언트가 그 프로젝트를 열 때 `.mcp.json` 을 자동으로
인식한다. `cargo-dist` 기반 prebuilt binary 배포는 추후 릴리스 예정.

## 작동 원리

atomic store JSON 이 단일 직접-검증 산출물이다:

```
typed mutate primitive ──► atomic store JSON  (단일 SSOT)
                                  │
                  mnemosyne-cli query / report-*  (읽기 투영)
```

전형적인 mutation 흐름:

1. 작성자나 AI 가 typed primitive 호출 (예: `set_section_intent`).
2. Primitive 가 쓰기 전에 atomic 불변식 (cross-ref orphan reject,
   append-only / frozen-ledger) 강제.
3. 통과 시 atomic store JSON 을 temp 파일 + atomic rename 으로 쓴다.
4. `validate-workspace` 가 이후 매 호출에서 store 불변식 (T1 orphan,
   citation hygiene, drift) 을 재검증.

markdown-render 모델(tera 템플릿 → `GENERATED.md`, `parse(emit) ==
typed_facts` round-trip 게이트)은 Round 400 에서 제거됨: store 가 단일
직접-검증 SSOT 이고, 사람은 `mnemosyne-cli query` 로 디자인 히스토리를
읽으며, spec 내용은 커밋된 EPUB 에 산다. 읽기 경로는 atomic store 에서
SectionView JSON 을 바로 반환.

CLI / MCP 서버 / pre-commit hook — 어디서 호출하든 동일한 코드 경로
(`mnemosyne-atomic` 의 typed mutate primitive + `mnemosyne-validate` 의
검증) 를 거친다. 한 구현, 세 진입 표면.

## CI 통합

CI에서는 MCP가 필요 없다 — CLI만 있으면 충분:

```yaml
# .github/workflows/mnemosyne.yml
on: [push, pull_request]
jobs:
  validate:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo install --git https://github.com/newmassrael/mnemosyne mnemosyne-cli
      - run: mnemosyne-cli validate-workspace
      - run: mnemosyne-cli validate-code-refs   # 선택 사항, mnemosyne.toml 에 [plugins.set_equality_validator] 가 있을 때
```

동일한 세 명령 + `cargo clippy --workspace --all-targets` gate 가
tracked 된 `.githooks/` 디렉토리에 wired. clone 마다 한 번 설치:

```bash
git config core.hooksPath .githooks
```

3 개의 hook 가 자동 실행된다:
- `pre-commit` — code-citation defense, workspace validate (atomic
  sidecar 가 staged 일 때), `cargo fmt --all --check` (`.rs` 가 staged
  일 때).
- `commit-msg` — `COMMIT_FORMAT.md` 강제 (subject ≤ 72 bytes, body
  ≤ 72 bytes / line, 1–3 bullets, English + 타이포그래픽 화이트리스트).
- `pre-push` — `validate-workspace` + 포맷 검사, 그리고 직전 커밋의
  호스티드 런이 무엇을 찾았는지 보고.

두 hook 중 어느 쪽도 트리를 컴파일하지 않는다. 워크스페이스 clippy,
별도 in-repo 워크스페이스, 「컴파일한 테스트는 CI 가 돈다」 게이트가
모두 호스티드 job 이라 push 는 초 단위다. 로컬 hook 은 러너가 못 하는
것과 커밋을 즉시 멈춰야 하는 것만 진다 — `RULEBOOK.md` 가 적는 배치
규칙이고, `git_hooks_smoke` 는 「hook 에서 나가 아무 데도 안 간」
게이트를 거절한다.

Citation defense baseline 이 깨끗해지면 `mnemosyne.toml` 에서
`severity_*` 를 `warn` → `reject` 로 승격하면, 이후 새 hallucinated
인용을 도입하는 모든 커밋이 hook 단에서 차단된다.

## 설계 고찰

주요 설계 결정과 검토했던 대안들. 자기 의견이 있는 프로젝트에 Mnemosyne
를 도입할 때 참고용.

### 왜 atomic store 인가, raw markdown 이 아니라

순수 마크다운 표면은 AI 에이전트에게 세 가지 구조적 실패 모드를 노출한다:

- `§3` 을 고치려는 정규식이 코드 펜스 안에서 잘못 매치된다.
- 헤딩 이름 변경이 200개의 cross-ref 를 조용히 무효화한다.
- "개선" 한 줄이 frozen ledger 항목을 다시 써서 히스토리를 잃는다.

Typed atomic store 는 이 셋을 모두 mechanical reject 로 변환한다:

- T1 — 존재하지 않는 `§N` 타겟이 쓰기 시점에 reject 된다.
- 헤딩 이름 변경은 `set_section_*` 를 통해 모든 cross_ref 를 원자적으로
  갱신한다.
- T2 — sub_bullet 삭제는 jaccard inclusion 으로 reject 된다.

### 왜 단일 JSON 파일인가, 데이터베이스가 아니라

검토 대상: RocksDB, sled, LMDB, XTDB, Datomic. Phase -1A 측정 스파이크
(`bench/` 워크스페이스) 에서 RocksDB CF + 24 B 고정폭 composite key 가
per-fact 레이어의 §3 SLA 예산을 만족함을 확인했다.

그러나 **workspace-scope** atomic store (Section + ChangelogEntry typed
facts) 에서는 풀-DB 오버헤드가 얻는 게 없다 — 워크스페이스는 작고, 접근
패턴은 "전체 파일 로드 → 한 번 mutate → 재렌더" 일 뿐이다. 단일 JSON 을
temp + atomic rename 으로 쓰면 충분하다.

RocksDB 는 `mnemosyne-store` 크레이트에 배선되어 있고 `mnemosyne-index` /
`mnemosyne-facts` / `mnemosyne-server` 가 소비한다 — **CLI 는 아니다.**
CLI 는 이 크레이트에 의존하지 않는다. 이 문단은 Round 623 까지 CLI 의
commit 동사가 트랜잭션을 column family 에 기록한다고 서술했지만, 그런
동사는 dispatch 된 적이 없다. 일상적으로 쓰는 validate / mutate / query 경로는 JSON 파일만
건드린다. §4 10-CF 스키마를 50K-asset 워크로드에서 본격 활용하는
per-branch fact 레이어는 Phase 1+ 스코프다.

### 왜 frozen ledger 인가, git 히스토리가 아니라

Git 은 *파일* 변경을 추적한다. Frozen ledger 는 *결정* 변경을 추적한다.
같지 않다:

- 파일 이름 변경이 그 안의 결정 히스토리를 잃는다.
- Squash-merge 가 개별 결정 커밋을 합쳐 버린다.
- Cherry-pick 이 결정 순서를 임의로 재배치한다.

ChangelogEntry 시퀀스는 항목이 착지할 때 한 번 찍히고 다시 쓰이지 않는
`seq` 로 정렬되며, 매 mutation 마다 다시 검증된다. Audit 용도에서 git 보다 강한 보장이다.

### 왜 typed primitive 인가, LSP 식 텍스트 편집이 아니라

LSP 편집은 텍스트 범위 단위로 동작한다. Mnemosyne primitive 는 typed
field 단위다. 한 논리적 변경이 여러 영역을 건드릴 때 차이가 드러난다:

- LSP "§39 → §40 rename": 작성자가 정규식을 쓰고 정확성을 기도한다.
- Mnemosyne `set_section_impact_scope(target=§40)`: validator 가 §40
  존재를 확인하고, store 안의 모든 cross_ref 를 원자적으로 갱신한다.

비용: mutation 은 typed API 를 통과해야 한다. 효익: "정규식이 엉뚱한
곳을 잡았다" 류의 버그가 구조적으로 0 이다.

### 왜 AI 통합 표면에 MCP 인가

검토 대상: custom JSON-RPC, gRPC, vendor-specific extension, 평범한
CLI 호출. MCP 채택 사유:

- 벤더 횡단 표준 (Claude Code, Cursor, Cline, Continue, Copilot Chat
  모두 지원).
- Tool 인자가 프로토콜 레이어에서 JSONSchema 로 검증된다.
- Resource 표면이 개념 문서를 에이전트 컨텍스트에 자동 로드하므로,
  에이전트가 mutate 전에 규칙을 학습한다.

`mnemosyne-mcp` 서버는 프로덕션 CLI 를 래핑한다. Validation 로직은
단일 source 로 유지된다.

### 왜 cascade query 에 Salsa 인가

검토 대상: Differential Dataflow, Adapton, 수동 invalidation. Salsa
채택 사유:

- Field-level 의존성 추적 (Round 92 fine-grained 레이어).
- Byte-equal memoization 안정성 — 프로세스 간에도 동일.
- `#[salsa::input/tracked/db]` 컴파일 타임 통합으로 cascade 정의가
  query body 옆에 머문다.

Phase 1.5 cascade-gate full-scale 측정 (50K asset 워크로드) 이
per-record 패턴이 §11 SLA 예산까지 스케일하는지 검증할 예정이다.

### 닫힌 형 스키마 (Phase 0)

네 entity kind (Section / ChangelogEntry / FrozenList / CrossRef) 는
closed-form 이다. 사용자 정의 kind, 추가 entity, 스키마 확장은
명시적으로 Phase 0 의 *비*기능 — Phase 1.5+ 스키마 decomposition (별도
spec round) 의 작업이다.

Phase 0 에서 스키마를 닫음으로써:

- Validator 가 단순해진다 (플러그인 로더 경로 없음).
- 타입드-fact 모델과 검증이 단순하게 유지된다.
- 5-language emit (Rust + Kotlin + Python + C++ + Protobuf) 이 처리
  가능해진다. Salsa cascade 의미는 Rust-only 로 남는다 — 점진적 계산
  보장을 다른 언어로 옮기는 것은 out of paradigm 으로 판단했다.

## 문서

- [docs/GETTING_STARTED.md](docs/GETTING_STARTED.md) — 5분 셋업 가이드.
- [docs/SCHEMA_GUIDE.md](docs/SCHEMA_GUIDE.md) — `mnemosyne.toml` 모든
  필드 + preset.
- `mnemosyne-cli query` — Mnemosyne 자체 디자인 히스토리 (atomic store
  changelog); spec 내용은 커밋된 EPUB 에 산다.
- [CLAUDE.md](CLAUDE.md) — Mnemosyne *자체*를 작업할 때의 Claude Code
  가이드.
- [COMMIT_FORMAT.md](COMMIT_FORMAT.md) — 커밋 메시지 규약.

이미 MCP 세션 안에 들어온 AI 에이전트의 canonical 온보딩 순서:

1. `mnemosyne://concepts/overview`
2. `mnemosyne://concepts/anti-patterns`
3. `mnemosyne://concepts/atomic-store`
4. `mnemosyne://concepts/frozen-ledger`
5. `mnemosyne://concepts/tier-rules`
6. `mnemosyne://concepts/workflow`

## 로드맵

Mnemosyne 의 핵심 추상화 — *AI 가 편집하는 마크다운 문서는 안전을 위해
typed invariants 가 필요하다* — 는 디자인 문서를 훌쩍 넘어서 일반화된다.
로드맵은 그 일반화 방향을 따라간다: 동일한 primitive (Section / CrossRef
/ ChangelogEntry / FrozenList), 동일한 무결성 보장 (T1 / T2 / Path B),
그 위에 얹는 schema 만 달라진다.

### Phase 0 — 디자인 문서 라이프사이클 (현재)

프로덕션 dogfood. Mnemosyne 자체 디자인 히스토리가 atomic store 를
통과한다. Round 252-272 hardening arc 가 핵심 무결성 gap 들을 닫았다:

- T1 cross-doc orphan reject + `[[orphan_ledger]]` opt-in carry
  (정당한 legacy 참조용).
- Atomic axis `decision_status` field + author-time + validate-time 가드
  (T1 rule 4 양 축에 걸쳐서).
- Code-citation defense reject 모드 (`severity_missing` /
  `severity_binding` = `reject`) — pre-commit 단에서 hallucinated spec
  참조 차단.
- 양방향 Spec ↔ Code binding — `Section.bindings` (타입 있는 trace-link
  edge: `kind = implements` «satisfy» / `references` «trace») + 세 edge
  set-equality 검출 (`CitationUnbound` + `ImplementationUnbacked` +
  `ImplementationMissing`; 마지막은 `implements`만 coverage 로 카운트).
- Atomic ChangelogEntry mutate API (append-only 감사 half + 별도 publishable
  view) — 단일 직접-검증 SSOT.

### Phase 1 — 서사 매체 어댑터 (BUILT, 사용 중)

**이 절은 미래를 서술했다. 그것은 현재다.** 서사 절반은 Round 430부터
지어졌고, `validate-continuity` 가 게이트하며, 850+ fact 스토어 위에서
분기형 비주얼 노벨을 저작하는 실제 소비자가 있다. 스토리 월드를 저작하러
왔다면 이르지 않다 — `mnemosyne-cli describe-schema` 부터 시작하라.

실제로 지어진 것은 이 절이 예전에 상상하던 것(Character / Faction 같은
장르별 entity 타입, `set_character_eye_color` 같은 primitive)과 크게
다르다. 진짜 모델은 **매체 중립적이고 관점적(perspectival)** 이다:

- **frame** — 그 fact 를 누구의 믿음으로 갖는가. fact 는 "참"이 아니라
  *어떤 frame 안에서* 참이다. 신뢰할 수 없는 화자가 예외가 아니라 native.
- **branch** — 어느 세계선/플레이스루에서 성립하는가.
- **entity + predicate** — 닫힌 장르 schema 가 아니라 **열린** 레지스트리
  (`add-predicate`). typed claim 은 subject–predicate–object.
- **narrative fact** — claim + frame + branch + canon 좌표 + evidence,
  `conflicts_with` / `supersedes_in_frame` / `pays_off` edge.
- **declarative rule** — `Exclusive` / `Transition` / `Interval`
  (= world-state / 소유 모델).
- **disclosure plan** — 어떤 *telling* 이 독자·플레이어에게 무엇을 언제.
- **projection** — fork tree, playable world (map locator), quest graph.

아래 장르 노트는 *동기가 된* 위험으로 남겨둔다. 역사로 읽으라 — 기반이
존재하는 이유이지, 기반에 대한 서술이 아니다:

- **장편 픽션 초고 관리.** 2장에서 정립된 캐릭터 눈 색깔이 15장과
  일치해야 한다. rename 된 세력이 무관한 장면 40개에 orphan 참조를
  남기면 안 된다. atomic-store + T1 invariant 가 직접 lift 된다 —
  바뀌는 것은 entity schema (Character / Location / Faction / Scene) 와
  mutate primitive (`set_character_eye_color`,
  `rename_faction_with_cascade`).
- **게임 스크립트 (인터랙티브 픽션, 다이얼로그 트리, 분기 서사).**
  분기 타겟이 resolve 되어야 한다. 장면 간 캐릭터 다이얼로그 schema 가
  일관되어야 한다. 조건 플래그 참조 (`if metPirateKing`) 가 dangling
  되면 안 된다. 동일한 T1 cross-ref orphan reject — section graph 대신
  scene graph 에 적용.
- **TRPG 캠페인 노트.** NPC stat block, location 배경, plot beat 감사
  trail. GM 의 "세 세션 전에 내가 뭘 정했지" 문제는 정확히 frozen-ledger
  문제다 — git history 가 결정 provenance 를 carry 하지 않지만, 세션
  번호로 정렬된 ChangelogEntry 스트림은 한다.
- **월드빌딩 위키.** 세력 관계, 타임라인 일관성, 마법 시스템 제약. 항목
  간 참조는 orphan reject 가 필요하고, "마법 법칙" 변경은 frozen-ledger
  의미가 필요하다 — 그래야 retroactive edit 이 앞선 10개 챕터를 조용히
  모순시키지 않는다.
- **캐릭터 바이블.** 이름 표기 normalization, 나이/타임라인 산수,
  관계 그래프 일관성. 디자인 문서와 동일한 위험, 다른 schema 필드.

Phase 1 priority audit (Round 172) 에서 fictional adapter 는 6.00 /
3.00× margin 으로 Phase 1 첫 진입 대상으로 채택. 선택 사유: (a) AI
매개 작성 workflow 가 이 영역에 이미 존재, (b) 자산당 카운트가
workspace-scope JSON store 에 DB migration 없이 들어맞는 규모, (c)
무결성 파괴 실패 모드가 end user 에게 보인다 — 독자가 캐릭터 눈 색깔이
바이블과 모순되는 걸 알아챈다 — 그래서 validator reject mode 의
calibration 이 잘 유지된다.

Round 172 감사의 베팅은 적중했지만, 예측한 모양은 아니었다: 승부처는
장르별 entity schema 가 아니라 fact 를 **관점적으로**(frame + branch)
만든 것이었다. 위의 눈 색깔 예시는 typed claim + `Exclusive` 규칙으로
처리된다 — `set_character_eye_color` primitive 는 없고, 있어서도 안 된다.

### Phase 1.5 — Cascade-gate 풀스케일 측정

현재 workspace scope 에서 사용 중인 per-record Salsa cascade 패턴이
50K-asset 워크로드에서 발표된 p95 예산을 만족하는지 검증. Phase -1A
측정 spike (`bench/` 워크스페이스, historical baseline 으로 보존) 의
substrate 가 carry 된다. 노벨-규모 (~50K facts) 워크스페이스를 효율적으로
관리할 narrative 매체 어댑터의 인프라 선결 조건.

### 로드맵에 *없는* 것

위 항목들은 audit ledger 의 *registered carry* — 약속이 아니다. Phase 0
스택 안정성이 진입 gating 기준이다. 코드베이스는 "현재 작동하며
dogfood 된 것" 과 "priority audit 에 이름이 등록된 것" 을 의도적으로
분리한다 — registered carry 가 어떤 특정 timeline 에 ship 된다는 함의는
없다.

## 라이선스

MIT 또는 Apache-2.0 (선택).
