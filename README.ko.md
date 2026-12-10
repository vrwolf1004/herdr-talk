# herdr-talk

[English](README.md) | [**한국어**](README.ko.md)

지원 언어: 영어 · 한국어 · 러시아어 · 프랑스어 · 스페인어 · 독일어 · 일본어

herdr 안에서 다른 PC의 사람과 채팅합니다. 같은 네트워크의 상대와 채팅 서버 없이 직접 연결됩니다.

## 대시보드 디자인

채팅 pane (Python 판, 기본):

```text
▣ HERDR-TALK                                                    SYS.VER 1.0
────────────────────────────────────────────────────────────────────────
COMMUNICATION LOG
herdr-talk: 당신의 이름은 '서연'입니다 (TCP 포트 55668). 명령어는 /help를 입력하세요.
[23:33] 서연 (나) : 하하
[23:33] 하준 : dho
CONNECTED NODES
HOST/YOU 서연, 하준, 지호
────────────────────────────────────────────────────────────────────────
MESSAGE > 메시지를 입력하세요...
[방장]  상대: 2 · CLOUD SERVICE · room ID: PRXALBYO · setup code: HBJW1MI5   [CONNECTED]  Ctrl+H 도움말
```

- 메시지 줄은 `[HH:MM] 이름 : 내용` 형식입니다. 내 메시지는 이름 뒤에 `(나)`가 붙습니다.
- 상태 줄에는 방장 표시 `[방장]`, 상대 수, 모드(`BASE STATION` 또는 `CLOUD SERVICE`)가 나오고, 클라우드 모드에서는 방 ID와 설정 코드도 나옵니다. 문제가 있으면 뒤에 덧붙입니다.
- `Ctrl+H`는 도움말을 열고 `Esc`로 닫습니다. `F3`은 언어 전환입니다. `Ctrl+Q`를 누르면 묻고, `y`로 종료합니다.

이 플러그인은 Agents 사이드바 블록 대신 채팅 pane을 사용합니다. 현재 구현은 같은 LAN에서만 동작하며 UDP 브로드캐스트로 상대를 찾고 TCP로 메시지를 직접 보냅니다. 확인된 상대와의 메시지는 암호화됩니다(Noise). 메시지는 저장되지 않습니다. 자세한 내용은 [설정: 암호화](docs/configuration.md#encryption)를 참고하세요.

## 설치

```sh
herdr plugin install vrwolf1004/herdr-talk/rust
```

Rust 도구 체인이 없거나 실행 파일 내려받기를 피하려면 Python 판을 쓰세요. Python 3만 있으면 됩니다.

```sh
herdr plugin install vrwolf1004/herdr-talk/python
```

Python 판은 로컬 `herdr-dock-grid` 링크도 필요합니다: `herdr plugin link <herdr-dock-grid 경로>`.

Python 판도 Rust 판과 같은 방식으로 암호화합니다 (순수 Python, 추가 패키지 없음). 코드를 비교하고 `/join` 하면 두 판이 서로 대화합니다. 키가 없는 옛 Python 판과 대화할 때만 Rust 쪽 `config.json`에 `"plaintext": true`가 필요합니다. [docs/encryption-protocol.md](docs/encryption-protocol.md) 참고.

## 액션

| 액션 | 기능 |
| --- | --- |
| `open` | 현재 pane 아래에 채팅 pane 열기 |
| `dock-start` | `herdr-dock` 워크스페이스에 대화 블록을 띄웁니다 |
| `dock-stop` | 도크 블록을 숨깁니다 |

herdr pane 안에서 액션을 실행해야 합니다. 직접 pane을 여는 방법, 채팅 명령, 네트워크 요구 사항은 [사용법](docs/usage.ko.md)을 참고하세요.

## 요구 사항

- Windows, Linux, macOS
- Python 3: Windows 에서는 `python`, Linux·macOS 에서는 `python3` 명령입니다 (`herdr-plugin.toml` 과 같음).
- herdr 0.9.0 이상
- 두 PC가 같은 네트워크에 있고 방화벽에서 탐색과 TCP 통신을 허용해야 함

## 문서

- [사용법 (한국어)](docs/usage.ko.md)
- [Usage (English)](docs/usage.md)
- [설정](docs/configuration.md)
- [운영자 가이드 (Supabase, 설정 코드)](docs/operator-setup.md)
- [문제 해결](docs/troubleshooting.md)
- [개발](docs/development.md)
- [할 일](docs/todo.md)
- [추가 항목](docs/readme-extras.ko.md): README에서 옮긴 항목

## 프로젝트 응원하기

프로젝트가 도움이 되셨다면 커피 한 잔으로 개발을 응원해 주세요.

[![Ko-fi에서 응원하기](https://img.shields.io/badge/Ko--fi-%EC%9D%91%EC%9B%90%ED%95%98%EA%B8%B0-FF5E5B?style=for-the-badge&logo=buymeacoffee&logoColor=white)](https://ko-fi.com/dev_ohyt)
