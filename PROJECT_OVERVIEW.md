# PROJECT_OVERVIEW.md

Szczegółowy, oparty wyłącznie na faktycznej treści kodu (nie na domysłach) opis
projektu **Loom** — natywnego menedżera plików dla Linuksa.
Dokument wygenerowany przez przeczytanie `Cargo.toml`, wszystkich 34 plików
źródłowych `src/**/*.rs`, `docs/comparison.md`, `docs/plugin-api.md`,
`examples/plugins/demo.lua`, historii commitów oraz uruchomienie `cargo test`.
Projekt **nie ma pliku README** — ten dokument częściowo wypełnia tę lukę.

---

## 1. Czym jest projekt

To natywny (Rust, skompilowany do binarki, nie Electron/webowy) **menedżer
plików dla środowisk GTK4/libadwaita na Linuksie**, celowany przede wszystkim
w Wayland (testy startowe w `docs/comparison.md` wykonywane pod kompozytorem
`niri`). Application ID: `io.github.scplegion.Loom`
(`src/main.rs:20`).

Projekt jawnie pozycjonuje się względem dwóch referencyjnych menedżerów
plików z ekosystemu GTK — **Thunar** i **Nautilus (GNOME Files)** — i cały
dokument `docs/comparison.md` jest uczciwym, punkt-po-punkcie porównaniem
("Ahead of both" / "Roughly at parity" / "Gaps"), łącznie z realnie
zmierzonym opóźnieniem startu (~377 ms vs ~273 ms Thunar / ~292 ms Nautilus).

**Problem, który rozwiązuje / propozycja wartości:**
- Thunar nie ma API do skryptowania — tylko zewnętrzne "Custom Actions"
  (komendy powłoki). Ten projekt dodaje pełny **system pluginów Lua**
  (`src/plugins/`) z hookami zdarzeń, własnymi kolumnami, wpisami w menu
  kontekstowym i API plikowym/procesowym — architektura celowo
  language-agnostic, żeby w przyszłości dołożyć backend JS/Python bez
  przepisywania reszty aplikacji.
- Nautilus nie ma wbudowanego podglądu kodu z podświetlaniem składni — ten
  projekt ma go wbudowanego (`syntect`, pierwsze 512 KB, `src/ui/preview_pane.rs`; pod podglądem linia metadanych: wymiary/format obrazu, liczba linii + kodowanie tekstu, liczba elementów folderu, w innym razie MIME + rozmiar — formatowanie w `core/preview_info.rs`).
- Thunar wymaga osobnego demona `tumblerd` do miniatur — tu miniatury
  działają "in-process" przez `gdk_pixbuf` bez dodatkowego procesu.
- Obydwa konkurenci nie mają jawnie przetestowanej, udokumentowanej ochrony
  przed "zip bombami" przy rozpakowywaniu archiwów — tu jest to explicite
  zaimplementowane i przetestowane (`src/core/archive.rs`).

**Target user:** użytkownik desktopowego Linuksa na GTK4/libadwaita
(zwłaszcza GNOME/Wayland), który chce menedżera plików bardziej
rozszerzalnego niż Thunar i z wbudowanymi możliwościami (podgląd, indeks,
sieć) bez doinstalowywania osobnych demonów, jak w Nautilusie.

**Uczciwie udokumentowane ograniczenia** (z `docs/comparison.md`, sekcja
"Stability under real, varied use"): projekt ma testy automatyczne i był
"smoke-testowany" przez uruchomienie realnej aplikacji, ale **nie był
używany jako codzienny driver przez nikogo** — w przeciwieństwie do
Thunara/Nautilusa, które mają za sobą lata takiego użycia.

---

## 2. Stack technologiczny

Źródło: `Cargo.toml` (edycja Rust 2024). Pełna lista zależności z wersjami
i uzasadnieniem wyboru (komentarze w `Cargo.toml` są nietypowo szczegółowe —
każda zależność ma wyjaśnione *dlaczego* akurat ta, a nie inna):

### Język i toolkit UI
| Zależność | Wersja | Rola |
|---|---|---|
| Rust (edition) | 2024 | język |
| `gtk4` (jako `gtk`) | 0.11.4, feature `v4_22` | toolkit UI, przypięty pod GTK 4.22.4 zainstalowane na maszynie deweloperskiej |
| `libadwaita` | 0.9.1, feature `v1_9` | widżety adaptacyjne GNOME (`ToolbarView`, `StatusPage`, `AlertDialog`, `PreferencesWindow`), pod libadwaita 1.9.2 |
| `gio` / `glib` | 0.22.8 | GObject/GIO — akcje, `MainContext`, `VolumeMonitor`, `RecentManager`, `MountOperation` |

### Async runtime
| Zależność | Wersja | Rola |
|---|---|---|
| `tokio` | 1.52.3, features `rt-multi-thread, fs, macros, sync, time, process` | jeden globalny multi-threaded `Runtime` (`src/core/runtime.rs`) dla całego I/O |
| `futures` | 0.3.32 | pomocnicze combinatory async |
| `async-channel` | 2.5.0 | most między wynikiem taska tokio a `glib::MainContext` (GTK main loop nie jest Send-friendly) |

### D-Bus / obserwacja systemu plików
| Zależność | Wersja | Rola |
|---|---|---|
| `zbus` | 5.16.0, `default-features = false`, feature `tokio` | D-Bus (UDisks2/NetworkManager — zadeklarowane, ale bezpośrednie użycie D-Bus nie zostało odnalezione w `src/core` poza deklaracją; dyski listowane są przez `lsblk`, nie D-Bus) |
| `notify` | 8.2.0 | inotify/fs-events |
| `notify-debouncer-full` | 0.7.0 | dławienie serii zdarzeń (np. w trakcie kopiowania) do jednego odświeżenia UI |

### Trwałość danych
| Zależność | Wersja | Rola |
|---|---|---|
| `rusqlite` | 0.40.1, feature `bundled` (statycznie linkowany SQLite) | dwie osobne bazy: `folder_state.db` (`src/core/folder_db.rs`) i `index.db` (`src/core/index_db.rs`) |

### Wykrywanie typu pliku, sortowanie, fuzzy search
| Zależność | Wersja | Rola |
|---|---|---|
| `infer` | 0.19.0 | sniffing po magic-bytes dla plików bez rozszerzenia |
| `mime_guess` | 2.0.5 | rozszerzenie → MIME |
| `natord` | 1.0.9 | sortowanie naturalne ("file2" przed "file10") |
| `nucleo-matcher` | 0.3.1 | ten sam silnik fuzzy co helix/telescope-fzf-native — napędza Quick Open |

### Podgląd
| Zależność | Wersja | Rola |
|---|---|---|
| `syntect` | 5.3.0 | podświetlanie składni w panelu podglądu |
| *(brak crate `image`)* | — | dekodowanie miniatur idzie przez `gtk::gdk_pixbuf`/`gdk::Texture` — reużywa systemowe loadery gdk-pixbuf (szersze wsparcie formatów: SVG/WebP/HEIF przez pluginy systemowe) |

### Archiwa (extract + create)
| Zależność | Wersja | Formaty |
|---|---|---|
| `zip` | 8.6.0, `default-features = false`, feature `deflate` | `.zip` (tylko DEFLATE — świadomie bez AES/bzip2/lzma/ppmd/xz/zstd) |
| `tar` | 0.4.46 | `.tar` (wbudowana ochrona przed path traversal) |
| `flate2` | 1.1.9 (backend `rust_backend`/miniz_oxide, czysto Rust) | warstwa gzip dla `.tar.gz` |
| `bzip2` | 0.6.1 (domyślny feature `libbz2-rs-sys`, czysto Rust) | warstwa bzip2 dla `.tar.bz2` |
| `sevenz-rust2` | 0.21.3 (utrzymywany fork, oryginalny `sevenz-rust` porzucony) | `.7z` |
| *(brak crate)* | — | `.rar` — obsłużone przez shell-out do systemowego binarnego `unrar` (RAR jest własnościowy/opatentowany, brak wolnej implementacji w Rust) |

### Zgodność z XDG i narzędzia pomocnicze
| Zależność | Wersja | Rola |
|---|---|---|
| `trash` | 5.2.6 | zgodność z XDG Trash spec zamiast trwałego usuwania |
| `directories` | 6.0.0 | XDG base dirs (config/cache/data) |
| `chrono` | 0.4.45 | formatowanie/grupowanie dat |
| `percent-encoding` | 2.3.2 | — |
| `serde` / `serde_json` | 1.0.228 / 1.0.150 | (de)serializacja configu |
| `thiserror` | 2.0.18 | typowane błędy w modułach `core/` |
| `anyhow` | 1.0.103 | propagacja błędów w kleju `ui/`/`main.rs` |
| `once_cell` | 1.21.4 | leniwe statyki (m.in. `RUNTIME`) |
| `tracing` / `tracing-subscriber` | 0.1.44 / 0.3.23 | logowanie (`RUST_LOG`) |
| `mlua` | 0.12.0, features `lua54, vendored` | interpreter Lua 5.4 (vendored — brak zależności od systemowego Lua) dla systemu pluginów |

### Baza danych / infrastruktura
Brak zewnętrznej bazy danych czy backendu sieciowego — to aplikacja
desktopowa typu "single binary". Dwie **lokalne, wbudowane** bazy SQLite
(przez `rusqlite` z `bundled`), żadnego serwera, żadnego Dockera/CI (patrz
sekcja 9).

### Profil release
```toml
[profile.release]
lto = true
codegen-units = 1
strip = true
```

---

## 3. Architektura

### 3.1 Trzy warstwy modułów

```
src/
├── core/     — logika domenowa. Prawie żaden plik nie importuje GTK
│              (wyjątek: app_state.rs, który jest z definicji "GTK-aware"
│              łącznikiem między czystą logiką a UI)
├── plugins/  — system pluginów, sam podzielony na 2 podwarstwy
└── ui/       — GTK4/libadwaita: budowanie widżetów, akcje, dialogi
```

Reguła warstwowania jest **konsekwentnie udokumentowana w komentarzach**
niemal w każdym pliku `core/`: moduły takie jak `file_ops.rs`, `archive.rs`,
`fs_model.rs`, `indexer.rs`, `organize.rs`, `custom_actions.rs` to czyste,
asynchroniczne funkcje Rust bez świadomości GTK — mogłyby teoretycznie
zasilać dowolny inny UI. Jedynym miejscem, gdzie logika domenowa spotyka się
z GTK, jest `src/core/app_state.rs`.

### 3.2 `AppState` — centralny obiekt stanu (`src/core/app_state.rs`)

`AppState` to `#[derive(Clone)] struct AppState(Rc<AppStateInner>)` —
standardowy dla GTK/glib idiom: jeden-wątkowy, klonowalny uchwyt do stanu
z wewnętrzną mutowalnością przez `RefCell`/`Cell`. `AppStateInner` (~25 pól)
przechowuje m.in.:
- historię nawigacji (`back_stack`/`forward_stack`),
- `gio::ListStore` i `gtk::MultiSelection` widoku plików,
- schowek (`clipboard: RefCell<Option<(Vec<PathBuf>, ClipboardMode)>>`),
- stos undo/redo (`UndoStack`),
- watcher katalogu, indeks fuzzy-search, referencje do dwóch baz SQLite,
- `plugin_manager: RefCell<Option<Rc<PluginManager>>>`,
- kolejkę zdarzeń dla pluginów (`pending_plugin_events`).

**Ważne:** każda karta (tab) ma **własną, niezależną instancję `AppState`**
(patrz 3.4) — nie ma jednego globalnego stanu aplikacji.

### 3.3 Wzorzec mostkowania async → GTK main loop

Powtarzany identycznie w dosłownie każdym miejscu, gdzie trzeba wykonać I/O
bez blokowania wątku UI (`src/core/runtime.rs` + wzorzec użyty ~12 razy w
`app_state.rs` i kilkukrotnie w `ui/`):

```rust
// core/runtime.rs — jeden globalny, leniwie inicjalizowany multi-thread Runtime
pub static RUNTIME: Lazy<Runtime> = Lazy::new(|| Runtime::new().expect(...));

// wzorzec użycia:
let (sender, receiver) = async_channel::unbounded::<T>();
RUNTIME.spawn(async move {
    let result = some_async_core_fn(...).await;   // np. file_ops::copy_paths
    let _ = sender.send(result).await;
});
glib::MainContext::default().spawn_local(async move {
    if let Ok(result) = receiver.recv().await {
        // bezpieczna mutacja widżetów GTK tutaj, na wątku głównym
    }
});
```

Świadome wyjątki od tego wzorca: `FolderDb` i `IndexDb` (SQLite) — operacje
lokalnej bazy trwają submilisekundowo, więc wołane są **synchronicznie na
wątku głównym**, nigdy nie przenoszone do `RUNTIME.spawn` (udokumentowane
wprost jako reguła w komentarzach obu plików). Podobnie `drives.rs`
(`lsblk -J`, jednorazowe wywołanie przy budowie sidebara) i
`network_locations.rs` (listowanie już zamontowanych GVfs mounts).

### 3.4 Architektura kart (tabs)

Jedno `adw::ApplicationWindow` zawiera `adw::TabView`. Każda karta ma
**w pełni niezależny `AppState`** budowany przez `build_tab()`
(`src/ui/window.rs`) — własną historię, zaznaczenie, watcher. Akcje `win.*`
są rejestrowane w `gio::SimpleActionGroup` osadzonej na korzeniu widżetu
danej karty (nie na współdzielonym oknie), więc która karta ma fokus,
decyduje które `win.*` odpali. Wyjątek: `app.new-tab`/`app.close-tab` są
zarejestrowane na `adw::Application`, bo muszą działać niezależnie od
fokusu.

Do powiązania `AppState` z konkretną `adw::TabPage` (żeby np. "nowa karta"
wiedziała, w jakim katalogu jest *aktualnie wybrana* karta) użyto GObject
qdata: `unsafe { page.set_data("app-state", state) }` /
`page.data::<AppState>("app-state")` — zamiast osobnej mapy `TabPage → AppState`.

**Zamykanie karty:** `connect_close_page` woła `AppState::teardown()`, który
zwalnia wszystko, co trzymałoby martwy stan przy życiu — watcher, zapisaną
grupę akcji `win` (jej domknięcia przechwytują stan) i callback
`on_dir_changed` — oraz unieważnia trwający skan (inkrementuje generację
przeładowania; `reload()` na zdemontowanym stanie jest no-opem). Długo żyjące
callbacki (sygnały procesowe, pętle w tle, domknięcia paska ścieżki, odświeżanie
dysków w sidebarze, dialog konfliktów) trzymają `WeakAppState`
(`AppState::downgrade()` → `upgrade()`), więc nie przedłużają życia zamkniętej
karty.

**Znane ograniczenie v1** (udokumentowane w kodzie): system pluginów,
kolumny wtyczek i event `Startup` są ładowane tylko dla `is_first_tab ==
true` — plugin działa efektywnie tylko w pierwszej karcie okna.

### 3.5 System pluginów — trzy podwarstwy

```
AppState  <-->  PluginApi (fasada Rust)  <-->  PluginRegistry (co plugin MOŻE zrobić)
                                                    ^
                                     LuaBackend (most mlua: JAK Lua to woła)
```

- **`src/plugins/registry.rs`** — warstwa *language-agnostic*. Definiuje
  `PluginRegistry`, `PluginApi`, `PluginInfo`, `EventKind`/`EventPayload`,
  `HookReg`, `MenuActionReg`, `MenuContext`, `ColumnReg`. Callbacki to
  `Box<dyn Fn(...)>` — zero wiedzy o mlua.
- **`src/plugins/lua_backend.rs`** — **jedyny plik importujący `mlua`**.
  Ładuje plik `.lua`, buduje tabelę `api` (funkcje domknięte nad klonem
  `PluginApi`), opakowuje Lua `Function` w `Box<dyn Fn>`.
- **`src/plugins/mod.rs`** — trait `ScriptBackend` (szew, w który wpięłoby
  się przyszłe zaplecze JS/Python) + `PluginManager` (właściciel rejestru
  i listy backendów, steruje discovery/loadingiem `*.lua` przy starcie).

**Bezpieczeństwo reentrancji (kluczowy mechanizm):** `PluginRegistry::emit()`
**nigdy** nie wywołuje hooka bezpośrednio — tylko wrzuca `(EventKind,
EventPayload)` do kolejki i planuje odtworzenie (`drain`) przez
`glib::source::idle_add_local_once`. Hooki więc uruchamiają się dopiero na
kolejnym obrocie pętli głównej GTK, z zerem otwartych pożyczek `RefCell`.
Limit `MAX_EVENTS_PER_DRAIN = 64` na jeden przebieg (chroni przed
nieskończonym ping-pongiem nawigacji A→B→A między dwoma hookami — po
przekroczeniu limitu planowany jest kolejny drain zamiast zapętlenia wątku
głównego). Każdy hook ma własny licznik błędów (`error_count`) i po
`MAX_CONSECUTIVE_HOOK_ERRORS = 5` błędach z rzędu jest automatycznie
wyłączany — inne hooki/pluginy działają dalej bez przerwy. To samo
dotyczy akcji menu i kolumn (każda ma własny `error_count`; udane
wywołanie zeruje licznik), a wyłączenie ustawia `PluginInfo.auto_disabled`
(pole w `registry.rs`; UI Ustawień go jeszcze nie wyświetla). Dodatkowe bezpieczniki kolejki:
`MAX_PENDING_EVENTS = 1024` (przepełniona kolejka porzuca nowe zdarzenia z
ostrzeżeniem) oraz **cascade breaker** — `MAX_SATURATED_DRAINS = 10` pełnych
przebiegów `drain` z rzędu (każdy po `MAX_EVENTS_PER_DRAIN`) przerywa kaskadę
(kolejka jest czyszczona, a hooki pluginów, których callbacki wygenerowały
resztę zdarzeń, są wyłączane i oznaczane `auto_disabled`). Cache wartości kolumn jest ograniczony do
`MAX_COLUMN_CACHE_ENTRIES = 10 000`.

**Sandbox Lua (`lua_backend.rs::new_sandboxed_lua`):** interpreter dostaje
tylko biblioteki `string`, `table`, `math`, `utf8`, `coroutine` — **bez**
`io`, `os`, `package`, `debug`; dodatkowo zerowane są `dofile`, `loadfile`,
`load`, `loadstring`, `require`, `collectgarbage` i `string.dump`.
- **Budżet czasu na wejście do Lua:** `CALL_BUDGET` = 250 ms (hook, akcja menu,
  kolumna, callbacki dialogów/procesów), `SETUP_BUDGET` = 500 ms (wczytanie
  chunka + `setup()`). Egzekwuje go hook instrukcji (co 10 000 instrukcji
  sprawdza `Deadline`) — a ponieważ `pcall`/`xpcall`/`coroutine.resume` są
  podmienione na wrappery (`SANDBOX_GUARDS`), które ponownie rzucają błąd
  watchdoga, plugin **nie może go połknąć**. Czas synchronicznych wywołań API po
  stronie Rusta nie jest liczony do budżetu (`Deadline::paused`).
- **Limit pamięci:** 64 MiB na interpreter (`set_memory_limit`).
- **Limity funkcji napisowych:** `string.rep` ≤ 16 MiB wyniku; `find`/`match`/
  `gmatch`/`gsub` (wzorce, nie `find` z `plain`) odrzucają tekst > 1 MiB i wzorzec
  > 256 B.
- **`api.read_file`:** tylko zwykłe pliki (nie FIFO/urządzenia), twardy limit
  1 MiB (`take`).
- **Nieudane `setup()` cofa rejestracje** (`unregister_plugin`): hooki, akcje
  menu i kolumny zarejestrowane przed błędem znikają.
- **`api.spawn`:** limit czasu 30 s, stdout/stderr po maks. 1 MiB (resztę
  się drenuje), `kill_on_drop(true)`.

Pełny opis eventów, API Lua i systemu kolumn/menu — patrz sekcja 6.2.

### 3.6 Inne istotne wzorce projektowe

- **Zapobieganie migotaniu (flicker-fix) w `reload()`:** `AppState`
  porównuje posortowany snapshot poprzednich wpisów (`last_entries`) +
  `last_group_by`/`last_compact_view` z nowym stanem katalogu — jeśli nic
  się nie zmieniło (typowo: odświeżenie wywołane przez watcher, a nie realną
  zmianę), `gio::ListStore` **nie jest niszczony i odbudowywany**
  (`store.remove_all()`), tylko pomijany.
- **Generacja przeładowania i koalescencja (`reload()`):** każdy `reload()` dla
  *innego* katalogu zwiększa `reload_generation` i unieważnia starszy skan
  (jego kontynuacja po powrocie porównuje generację i się wycofuje). Kolejne
  `reload()` dla *tego samego* katalogu, gdy jego skan już trwa
  (`plan_reload` → `ReloadPlan::Coalesce`), tylko ustawia `reload_pending` —
  ciągłe zdarzenia fs w wolnym folderze nie wywłaszczają już skanu, który
  nigdy by nie wylądował. Spinner „Loading…” pojawia się po 300 ms tylko dla
  nowego katalogu.
- **`NavSnapshot` — rollback nieudanej nawigacji:** przed zmianą historii
  `begin_navigation()` zapisuje katalog + stosy back/forward + tekst paska
  adresu (z pierwszej nawigacji po ostatnim wylądowanym skanie, więc łańcuch
  nawigacji, które nie wylądowały, cofa się do tego, co faktycznie na
  ekranie). Jeśli skan nowego katalogu się nie powiedzie, stan jest
  przywracany i dopiero wtedy `reload()` go ponownie synchronizuje.
- **"Group by date" jako czysta transformacja wyświetlania**
  (`build_grouped_rows`): wstawia syntetyczne wiersze-nagłówki
  (`FileEntry.is_group_header = true`) tylko do widoku, nie dotykając
  `last_entries` ani indeksu.
- **Ochrona przed zip-bombami** w `archive.rs`: `MAX_ENTRY_BYTES = 4 GiB`,
  `MAX_TOTAL_BYTES = 16 GiB`. Trójwarstwowa obrona: (1) sprawdzenie
  zadeklarowanego rozmiaru wpisu z góry, (2) twardy limit `Read::take` na
  faktycznie zapisane bajty (obrona przed skłamanym zadeklarowanym
  rozmiarem — częściowy plik jest kasowany, wpis pomijany), (3) narastający
  licznik całkowitych bajtów w całym archiwum — jego przekroczenie
  **przerywa całą ekstrakcję z błędem** (w przeciwieństwie do pojedynczego
  zbyt dużego wpisu, który jest tylko pomijany). Dotyczy zip/tar/7z —
  **nie** `.rar` (proces `unrar` sam kontroluje ekstrakcję, brak hooka
  per-wpis — udokumentowana, świadoma luka).
- **Bezpieczne budowanie komend powłoki** (`custom_actions.rs`):
  podstawianie `%f`/`%d` z cytowaniem POSIX (`'` → `'\''`) — jawnie
  przetestowana odporność na wstrzyknięcie powłoki przez złośliwą nazwę
  pliku.
- **Skanowanie iteracyjne, nie rekurencyjne:** `indexer.rs` i
  `file_ops::set_permissions_recursive` używają jawnego stosu roboczego
  zamiast rekurencji, żeby uniknąć przepełnienia stosu na głębokich
  drzewach katalogów; symlinki są wykrywane przez `entry.file_type()` (bez
  dodatkowego syscalla) i pomijane, żeby uniknąć nieskończonej pętli na
  cyklu symlinków.
- **Optymalizacja wydajności indeksera** (`indexer.rs`, opisana wprost w
  komentarzu wraz z benchmarkiem): odłożenie wywołania `entry.metadata()`
  tylko do tych <4% wpisów, które pasują rozszerzeniem do listy plików
  config-podobnych, dało **3.5× przyspieszenie** (7.13 s → 2.04 s,
  195 754 → 684 566 ścieżek/s) na realnym katalogu domowym z ~1.4 mln
  plików.

---

## 4. Struktura katalogów

```
Loom/
├── Cargo.toml, Cargo.lock       — manifest i lockfile
├── CLAUDE.md                    — pusty plik (brak instrukcji projektowych)
├── docs/
│   ├── comparison.md            — szczere porównanie funkcji vs Thunar/Nautilus,
│   │                               zmierzone opóźnienie startu, sekcja "Gaps"
│   └── plugin-api.md            — dokumentacja API dla autorów pluginów Lua
├── examples/
│   └── plugins/
│       └── demo.lua             — przykładowy plugin (34 linie)
└── src/
    ├── main.rs                  — punkt wejścia: adw::Application, parsowanie argv
    │
    ├── core/                    — logika domenowa (prawie bez GTK)
    │   ├── mod.rs                    — deklaracje 17 podmodułów
    │   ├── app_state.rs   (2099 linii) — centralny AppState, cały klej UI↔logika
    │   ├── archive.rs      (852 linie) — extract/create: zip/tar(.gz/.bz2)/7z/rar
    │   ├── file_ops.rs     (364 linie) — prymitywy fs: create/rename/chmod/trash/cp/mv
    │   ├── undo.rs         (377 linii) — stos undo/redo i wykonywanie operacji odwrotnych
    │   ├── config.rs       (261 linii) — Settings/Config + ConfigStore (JSON na dysku)
    │   ├── folder_db.rs    (245 linii) — SQLite: zapamiętany sort/group per folder
    │   ├── indexer.rs      (227 linii) — budowa indeksu quick-open + treści configów
    │   ├── index_db.rs     (170 linii) — SQLite: treść plików config-podobnych
    │   ├── fs_model.rs     (134 linie) — FileEntry + skanowanie katalogu
    │   ├── custom_actions.rs(105 linii)— Custom Actions (%f/%d, bezpieczne cytowanie)
    │   ├── drives.rs        (98 linii) — lista zamontowanych dysków (lsblk -J)
    │   ├── network_locations.rs(93)    — listowanie zamontowań GVfs (smb/sftp/ftp/dav)
    │   ├── unix_users.rs    (97 linii) — uid/gid → nazwa (parsowanie /etc/passwd,/group)
    │   ├── organize.rs      (84 linie) — "Organize now": plan + wykonanie wg reguł
    │   ├── categorize.rs    (43 linie) — dopasowanie pliku do CategoryRule
    │   ├── watcher.rs       (38 linii) — wrapper notify_debouncer_full
    │   └── runtime.rs        (8 linii) — globalny tokio::Runtime (RUNTIME)
    │
    ├── plugins/                 — system pluginów Lua
    │   ├── mod.rs          (136 linii) — trait ScriptBackend, PluginManager (discovery/load)
    │   ├── registry.rs     (640 linii) — warstwa language-agnostic: rejestr + PluginApi
    │   └── lua_backend.rs  (436 linii) — jedyny plik importujący mlua; tabela `api`
    │
    └── ui/                      — GTK4/libadwaita
        ├── mod.rs                    — deklaracje 15 podmodułów
        ├── window.rs       (946 linii) — główne okno, taby, WSZYSTKIE akcje win.*/app.*
        ├── file_view.rs    (863 linie) — ColumnView/GridView, kolumny, DnD, miniatury
        ├── settings_dialog.rs(529)     — adw::PreferencesWindow (4 strony ustawień)
        ├── bulk_rename_dialog.rs(443)  — masowa zmiana nazw (find/replace, numeracja)
        ├── sidebar.rs      (310 linii) — Places/Drives/Network/Trash/Recent/Starred/Bookmarks
        ├── quick_open.rs   (283 linie) — Ctrl+K: fuzzy search ścieżek + treści configów
        ├── category_rule_dialog.rs(272)— formularz edycji jednej CategoryRule
        ├── preview_pane.rs (268 linii) — panel podglądu (syntect / obraz / pusty)
        ├── properties_dialog.rs        — właściwości pliku (rozmiar folderu liczony asynchronicznie przez `core/folder_size.rs`, sumy kontrolne SHA-256/MD5 przez `core/checksum.rs`, Kopiuj ścieżkę, wymiary obrazu, cel symlinku, czas utworzenia/dostępu, podsumowanie wielu zaznaczonych elementów) + edytor chmod
        ├── connect_server_dialog.rs(251)— "Connect to Server" (GVfs mount)
        ├── recent_dialog.rs(241 linii) — dialog "Recent" (gtk::RecentManager)
        ├── trash_dialog.rs (239 linii) — dialog kosza (restore/delete/empty)
        ├── custom_action_dialog.rs(174)— formularz edycji jednej CustomAction
        ├── open_with_dialog.rs(104)    — picker "Otwórz za pomocą"
        ├── dialogs.rs       (73 linie) — generyczne prompt_text/confirm (adw::AlertDialog)
        ├── toolbar.rs       (34 linie) — pasek nawigacji (wstecz/dalej/góra + adres)
        ├── path_bar.rs                 — breadcrumb ↔ pole tekstowe (Ctrl+L), tytuł/podtytuł nagłówka
        ├── dnd.rs                      — wspólny DnD: podświetlenie `.drop-target`, COPY/MOVE (Ctrl), cele w sidebarze
        ├── conflict_dialog.rs          — dialog Skip / Keep Both / Replace dla istniejących celów
        ├── transfer_progress.rs        — pasek postępu kopiowania/przenoszenia z Cancel
        ├── theme.rs                    — stosowanie motywu (CssProvider, follow-system, custom.css, hot reload)
        └── theme_dialog.rs             — edytor motywu z podglądem na żywo
                                         (lista nie jest kompletna; `core/theme.rs` — `CustomTheme`,
                                         presety, `generate_css`, import/export JSON — jest GTK-free)
```

Razem: **11 882 linie Rust** w `src/` (34 pliki), zliczone `wc -l`.
Katalog `graphify-out/` obecny w repo to artefakt narzędzia do budowy grafu
wiedzy (`/graphify`) użytego do analizy tego repo — **nie jest częścią
aplikacji**.

---

## 5. Lista featurów

Pogrupowane funkcjonalnie, z odniesieniem do plików implementujących.
Źródło: bezpośrednia lektura kodu + `docs/comparison.md` (które samo jest
wynikiem realnego audytu funkcji, nie marketingu).

### 5.1 Nawigacja i karty
- Wiele kart (`adw::TabView`/`adw::TabBar`), każda z niezależnym stanem;
  nowa karta otwiera się w katalogu *aktualnie wybranej* karty, nie zawsze
  w Home — `src/ui/window.rs` (`build_window`, `build_tab`), `app.new-tab`.
- Historia wstecz/dalej/w górę — `src/ui/toolbar.rs`,
  `AppState::go_back/go_forward/go_up/navigate_to`.
- **Pasek ścieżki (breadcrumb)** — `src/ui/path_bar.rs`: jeden płaski przycisk
  na segment (ścieżka pod `$HOME` zaczyna się od „Home”, inna od „/”);
  zamienia się w zwykłe pole tekstowe po `Ctrl+L`, przycisku edycji lub
  kliknięciu w puste miejsce (pole z dopełnianiem Tab i Escape należy do
  wywołującego — `PathBar` tylko je opakowuje).
- **Tytuł nagłówka** = nazwa folderu („Home”/„Root” dla `~` i `/`) + podtytuł
  „N item(s)” (`path_bar::folder_title`/`items_subtitle`).
- **Zwijany sidebar** — `adw::OverlaySplitView` per karta; przełącznik w
  nagłówku i `F9` (`win.toggle-sidebar`); poniżej `600sp` szerokości okna
  (`adw::Breakpoint`) sidebary zwijają się automatycznie do nakładek, a po
  powiększeniu wracają do wyboru użytkownika (`window.rs::apply_collapsed`).
- **Stany ładowania/błędu**: wolny skan (>300 ms: mount sieciowy, ogromny
  folder) pokazuje `adw::Spinner`; nieudany skan pokazuje `adw::StatusPage`
  (osobne teksty dla `PermissionDenied` i `NotFound`) zamiast po cichu
  zostawiać poprzedni folder (`AppState::show_loading_page`, `scan_error_text`).
- Zakładki (Bookmarks) — folder-only, z porządkiem i przenoszeniem —
  `AppState::add_bookmark/remove_bookmark/move_bookmark`, `core/config.rs`
  (`Bookmark`).

### 5.2 Widok plików
- Widok listy (`gtk::ColumnView`) i siatki/ikon (`gtk::GridView`)
  współdzielące jeden `gio::ListStore`/`gtk::MultiSelection` —
  `src/ui/file_view.rs::build_file_view`.
- Opcjonalne kolumny Type/Permissions/Owner/Group (View → Columns),
  natywne przeciąganie nagłówków do zmiany kolejności
  (`column_view.set_reorderable(true)`) — `file_view.rs`, `window.rs`.
- Sortowanie po Name/Size/Modified z pamięcią per-folder w SQLite
  (`folder_db.rs`), grupowanie "wg daty" jako czysta transformacja
  wyświetlania.
- Widok kompaktowy (globalny toggle wysokości wiersza/ikon) —
  `Settings.compact_view`.
- Rzeczywiste miniatury obrazów bez osobnego demona (`gdk_pixbuf`,
  cache po ścieżce+rozmiarze+mtime) — `file_view.rs::image_thumbnail`.
- Drag-and-drop: wyciąganie plików do innych aplikacji, upuszczanie na
  folder/tło — `gtk::DragSource`/`gtk::DropTarget` w `file_view.rs`, wspólne
  helpery w `ui/dnd.rs`. Cel akceptuje COPY i MOVE (domyślnie MOVE; **Ctrl**
  podczas wewnętrznego przeciągania wybiera COPY — akcję negocjuje GTK,
  `dnd::wants_copy`/`copy_requested`; sprawdzenie klawisza z seat jest tylko
  fallbackiem, bo na Waylandzie bywa zawodne). Najechany cel dostaje klasę CSS
  `.drop-target` (podświetlenie). Upuszczanie działa też na wiersze sidebara:
  **Places, Drives, Bookmarks** (`dnd::accept_file_drops_on_rows`). Kończy się
  tymi samymi wejściami `AppState`, co wklejanie (dialog konfliktów, pasek
  postępu, undo).

### 5.3 Operacje na plikach + undo/redo
- Kopiuj/wytnij/wklej, nowy folder, zmiana nazwy, usuń do kosza / usuń
  trwale — `core/file_ops.rs`, `AppState` (metody `paste`, `rename_selected`,
  `delete_selected`, `create_new_folder`).
- **Nic nie jest nadpisywane po cichu** (`core/file_ops.rs`): kopiowanie,
  przenoszenie i zmiana nazwy mają semantykę *no-replace* (cel tworzony
  wyłącznie jeśli nie istnieje; `rename_noreplace` = `renameat2(RENAME_NOREPLACE)`
  z fallbackiem exists-check + `fs::rename`).
  - **Dialog konfliktów** (`ui/conflict_dialog.rs::ask_conflicts`): przy
    wklejaniu/„Copy to”/„Move to”/DnD, jeśli `plan_transfer` oznaczy istniejące
    cele, jedna odpowiedź dla całej paczki: **Skip / Keep Both / Replace**
    (Cancel nie robi nic). Keep Both → `nazwa (copy).ext` (ten sam schemat co
    Duplicate); Replace najpierw **przenosi stary plik do kosza**
    (`delete_to_trash_mapped`) i zapisuje to w tej samej paczce undo, więc
    cofnięcie go przywraca; jeśli zastępujący transfer się nie powiódł, stary
    plik wraca z kosza (`partition_replaced`).
  - **Pasek postępu z Cancel** (`ui/transfer_progress.rs`): „Copying 3 of 120 —
    45%”, pojawia się dopiero po 500 ms (krótkie kopie nic nie migają);
    kilka równoległych transferów → „N operations”, Cancel zatrzymuje
    wszystkie. Liczniki: `file_ops::TransferProgress` (atomiki + flaga
    anulowania, bez GTK); kopiowanie plików w kawałkach, więc anulowanie działa
    też wewnątrz dużego pliku, a niedokończony plik jest usuwany.
  - **Częściowa porażka**: `copy_paths`/`move_paths` zwracają
    `TransferOutcome` = ukończone pary + pierwszy błąd; undo jest zapisywane
    dla tego, co faktycznie się stało, a toast mówi „Pasted X of Y: błąd”.
  - **Guard copy-into-self**: folder nie może trafić do samego siebie ani
    potomka (`copy_recursive` odmawia; `transferable_paths` odfiltrowuje też
    nieistniejące źródła i przenoszenie do tego samego folderu).
  - **Symlinki kopiowane jako symlinki** (nigdy nie są śledzone; pętla
    `loop -> ..` jest bezpieczna); `measure` liczy symlink jako 1 element, 0 B.
  - **Przenoszenie**: zwykły `rename`; kopia + usunięcie **tylko** przy `EXDEV`
    (między systemami plików).
  - **Masowa zmiana nazw dwufazowa** (`rename_batch`): faza 1 → unikalne nazwy
    tymczasowe, faza 2 → nazwy docelowe, więc zamiany/przesunięcia
    (`a↔b`) działają; przy błędzie fazy 2 wszystko jest cofane do oryginalnych
    nazw (pliki, których nie da się odtworzyć, są wymienione w błędzie).
  - **Rozpakowanie zawsze do świeżego folderu** (`unique_sibling`: `nazwa`,
    potem `nazwa (copy)`…) — nigdy nie scala z istniejącym; **archiwa są
    zapisywane atomowo** (zip/tar.gz/7z budowane do ukrytego
    `.loom-tmp-*.part`, publikowane przez `hard_link` — nie nadpisze istniejącego
    pliku — i sprzątane przy błędzie). Tworzone archiwa zapisują symlinki jako
    symlinki (zip/tar.gz); `.7z` je pomija.
- **Undo/redo** z inline toastem "Undo" po skasowaniu, stos operacji
  odwrotnych z limitem 50 wpisów, operacje złożone (`UndoOp::Batch`)
  cofane/ponawiane jako jeden krok — `core/undo.rs`, `AppState::undo/redo`.
- Masowa zmiana nazw (Find & Replace lub numeracja sekwencyjna z podglądem
  na żywo), wykonywana jako jeden undoable batch —
  `src/ui/bulk_rename_dialog.rs`, `AppState::bulk_rename`.
- Edycja uprawnień (właściciel/grupa/inni × read/write/execute) z opcją
  rekursywnego zastosowania dla katalogów (chmod **bez** wsparcia undo,
  świadoma decyzja) — `src/ui/properties_dialog.rs`,
  `file_ops::set_permissions_recursive` (iteracyjnie, nigdy nie podąża za
  symlinkami).

### 5.4 Archiwa
- **Rozpakowanie**: `.zip`, `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz`/
  `.tbz2`, `.7z`, `.rar` (przez systemowy `unrar`) —
  `core/archive.rs::extract_zip/extract_tar/extract_7z/extract_rar`.
- **Kompresja**: `.zip`, `.tar.gz`, `.7z` (wybór formatu przy kompresji w
  menu) — `core/archive.rs::create_zip/create_tar_gz/create_7z`,
  `AppState::compress_selected(format: CompressFormat)`. Brak kompresji do
  `.rar` — brak wolnego kodera, trwała, udokumentowana luka.
- Ochrona przed zip-bombami (limity per-wpis i całościowe) dla
  zip/tar/7z — patrz sekcja 3.6.

### 5.5 Wyszukiwanie i indeksowanie
- **Quick Open** (Ctrl+K): fuzzy search ścieżek (`nucleo-matcher`) +
  wyszukiwanie treści w plikach config-podobnych (SQLite `LIKE`), z
  debounce 150 ms — `src/ui/quick_open.rs`, `AppState::search_quick_open`,
  `core/index_db.rs::search_content`.
- Indeks budowany w tle, iteracyjnie (nie rekurencyjnie), pomijający
  symlinki — `core/indexer.rs::build_index`. Zmierzona przepustowość:
  **~685 tys. ścieżek/s** na realnym katalogu domowym 1.4 mln plików /
  197 GB (`bench_build_index_against_home`, uruchamiany ręcznie).

### 5.6 Kategoryzacja i organizacja
- Reguły kategorii (dopasowanie po rozszerzeniu lub prefiksie MIME, kolor,
  ikona, docelowy podkatalog) — `core/config.rs` (`CategoryRule`,
  `MatchKind`), edytowane przez `src/ui/category_rule_dialog.rs`.
- "Organize now" — planuje i wykonuje przeniesienie plików do podkatalogów
  wg reguł, wywoływane **wyłącznie ręcznie** (nigdy automatycznie w tle) —
  `core/organize.rs::plan_organize/execute_organize`,
  `AppState::organize_now`. Znana luka: brak UI rozwiązywania konfliktów —
  plik którego cel już istnieje jest pomijany (nigdy nadpisywany; ani przy
  planowaniu, ani w `execute_organize`, jeśli cel pojawił się po
  zaplanowaniu), a po wykonaniu toast podaje liczbę pominiętych.

### 5.7 Custom Actions
- Definiowane przez użytkownika wpisy menu kontekstowego uruchamiające
  komendę powłoki z placeholderami `%f`/`%d`, bezpiecznie cytowane
  (POSIX single-quote escaping) — `core/custom_actions.rs`,
  `src/ui/custom_action_dialog.rs`.

### 5.8 Kosz (Trash)
- Lista, przywracanie, trwałe usuwanie pojedynczych wpisów, opróżnianie
  całego kosza — `core/file_ops.rs` (`list_trash`, `restore_from_trash`,
  `purge_trash_items`, `empty_trash`), `src/ui/trash_dialog.rs`.

### 5.9 Lokalizacje sieciowe (GVfs)
- "Connect to Server" (`smb://`, `sftp://`/`ssh://`, `ftp://`/`ftps://`,
  `dav://`/`davs://`) przez `gio::File::mount_enclosing_volume_future` +
  natywny `gtk::MountOperation` (dialog logowania bez własnego UI) —
  `src/ui/connect_server_dialog.rs`.
- Zamontowane udziały pojawiają się w sidebarze i przeglądane są jak
  zwykły lokalny folder — GVfs eksponuje każdy mount jako realną ścieżkę
  przez `gvfsd-fuse`, więc `std::fs`-owa warstwa skanowania/operacji nie
  wymaga osobnej ścieżki kodu URI — `core/network_locations.rs`.
- Pamięć ostatnich 8 adresów, jedno kliknięcie do ponownego połączenia —
  `Settings.network_history`, `connect_server_dialog::record_network_history`.

### 5.10 Recent / Starred
- **Recent**: dialog czytający współdzielony freedesktop.org
  `gtk::RecentManager` (`~/.local/share/recently-used.xbel` — ten sam plik,
  z którego korzysta każda aplikacja GTK/Qt w systemie, nie lista
  utrzymywana lokalnie przez tę aplikację) — `src/ui/recent_dialog.rs`.
- **Starred**: indywidualne oznaczanie plików i folderów jako ulubione
  (w przeciwieństwie do Bookmarks, które są tylko dla folderów), trwałe w
  `Config.starred`, własna sekcja w sidebarze —
  `AppState::toggle_starred/remove_starred`, `core/config.rs`.

### 5.11 Ustawienia
- `adw::PreferencesWindow` z 4 stronami: Categorization (CRUD reguł),
  Custom Actions (CRUD), General (debounce watchera, sortowanie domyślne,
  ustawienia indeksowania), Plugins (włącz/wyłącz, wyświetlanie błędów
  ładowania) — `src/ui/settings_dialog.rs`.

### 5.12 System pluginów Lua
Pełny opis architektury w sekcji 3.5, pełne API w sekcji 6.2. W skrócie:
- Zdarzenia (`api.on`): `startup`, `dir-changed`, `files-deleted`,
  `files-pasted`, `file-renamed`.
- Wpisy w menu kontekstowym (`api.add_menu_action`).
- Własne kolumny widoku listy (`api.add_column`), z cache'owaniem wartości
  per (kolumna, ścieżka).
- API plikowe/procesowe: `read_file`/`write_file` (limit 1 MiB),
  `spawn` (asynchroniczne uruchomienie procesu), `confirm`/`prompt`
  (natywne dialogi), `navigate`/`refresh`/`current_dir`/`selected_paths`,
  `log`.
- Autoloading z `~/.config/Loom/plugins/*.lua` przy starcie,
  włączanie/wyłączanie z Ustawień (efekt po restarcie).

### 5.13 Motywy
Kod: `src/core/theme.rs` (GTK-free: `CustomTheme`, presety, `generate_css`,
JSON), `src/ui/theme.rs` (stosowanie), `src/ui/theme_dialog.rs` (edytor),
wybór w Ustawieniach (`settings_dialog.rs`).
- **Wybór motywu** (`Settings.theme`, menu w `theme_choices`): System Default,
  **System Accent** (tylko zmienne `--accent-*` z `Settings.accent_color`, resztę
  zostawia systemowi; kolor tekstu na akcencie dobierany kontrastem),
  ręcznie pisane **Minimal** i **SCP Legion** (`data/themes/*.css`),
  **9 presetów danych** (`builtin_palettes`): Paper, Nord, Gruvbox Dark,
  Catppuccin Mocha, Catppuccin Latte, Dracula, Solarized Dark, Solarized Light,
  High Contrast Dark — plus motywy użytkownika (`custom:<id>`).
  Preset to `CustomTheme` (9 kolorów + `corner_radius` + `monospace`), a CSS
  generuje `generate_css`.
- **Follow system light/dark:** `Settings.theme_follow_system` + osobne sloty
  `theme_light` / `theme_dark`; wybierany jest slot zgodny ze schematem
  desktopu (`adw::StyleManager`), z nasłuchem na zmianę. Jeśli wybrany motyw
  jest jawnie ciemny/jasny wbrew systemowi, wymuszany jest pasujący schemat,
  żeby ciemna paleta nie wylądowała na jasnych domyślnych libadwaita.
- **Schemat per motyw:** `ThemeScheme` = `Auto` (domyślnie, z luminancji `bg`) /
  `Light` / `Dark`; stare motywy bez pola deserializują się jako `Auto`.
- **Import/eksport JSON** (`theme_to_json` / `theme_from_json`: każdy kolor
  musi być poprawnym hexem — błąd wymienia złe pola; kolory normalizowane,
  promień obcięty do 20, `id` nadawane na nowo) oraz **Duplicate** dla
  dowolnego motywu (wbudowanego też, przez `palette_for_id`/`palette_of`).
- **Podgląd na żywo w edytorze:** każda zmiana pola jest stosowana na całej
  aplikacji (`apply_custom_theme_preview`); zamknięcie bez zapisu przywraca
  skonfigurowany motyw. W trakcie podglądu watchery (zmiana schematu
  systemu, `custom.css`) nie nadpisują go.
- **`~/.config/Loom/custom.css`**: warstwa użytkownika nakładana na motyw
  (`STYLE_PROVIDER_PRIORITY_USER`), **przeładowywana na gorąco** przez
  `gio::FileMonitor`.
- **Podświetlanie składni w podglądzie** (`preview_pane.rs`) podąża za
  jasnym/ciemnym trybem (`StyleManager::is_dark`): `base16-ocean.dark` albo
  `InspiredGitHub`.

---

## 6. API / interfejs

To aplikacja desktopowa GUI — **nie ma REST/HTTP API**. "Interfejsem" są:
argument CLI, akcje GTK (`gio::SimpleAction`) i API pluginów Lua.

### 6.1 CLI / punkt wejścia (`src/main.rs`)
```
loom [OPCJE] [ŚCIEŻKA]
```
Opcjonalny argument pozycyjny — katalog startowy (domyślnie: katalog domowy
użytkownika przez `directories::BaseDirs`). `resolve_dir_arg` rozwija
wiodący `~` (nie każdy launcher, np. `Exec=` w `.desktop`, robi to za nas),
rozwiązuje ścieżki względne względem `cwd` procesu, a jeśli argument wskazuje
plik zamiast katalogu — otwiera jego katalog nadrzędny zamiast się wywalać.
Ścieżka, która nie istnieje, kończy się ostrzeżeniem na stderr i powrotem do
`$HOME`, zamiast po cichu przekazać `AppState` katalog, którego `reload()`
nie umie odczytać. `main()` woła `app.run_with_args(&[])`, więc GApplication
nie próbuje samo interpretować argv — parsowanie robione ręcznie przez
`std::env::args()` (`parse_start_dir`). Zmienna środowiskowa `RUST_LOG`
steruje poziomem logów (`tracing_subscriber`).

### 6.2 Akcje GTK (skonsolidowana lista z `src/ui/window.rs`)

**`app.*`** (na `adw::Application`, identyczne niezależnie od fokusu karty):
| Akcja | Skrót | Opis |
|---|---|---|
| `app.new-tab` | `Ctrl+T` | nowa karta w katalogu aktualnie wybranej karty |
| `app.close-tab` | `Ctrl+W` | zamyka kartę (odmawia dla ostatniej) |
| `app.reopen-closed-tab` | `Ctrl+Shift+T` | przywraca ostatnio zamkniętą kartę (stos max 10 katalogów) |
| `app.next-tab` / `app.prev-tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PageDown` / `Ctrl+PageUp` | następna / poprzednia karta (zawijanie) |
| `app.goto-tab` (parametr int32) | `Alt+1`…`Alt+9` | karta N (`Alt+9` = ostatnia) |
| `app.open-tab-at` (parametr bytestring = ścieżka) | — | nowa karta w podanym katalogu (środkowy klik na folderze, „Open in New Tab”) |

**`win.*`** (per-karta, `SimpleActionGroup` na korzeniu widżetu karty):
| Akcja | Skrót | Opis |
|---|---|---|
| `win.new-folder` | `Ctrl+Shift+N` | nowy folder |
| `win.new-file` | `Ctrl+Alt+N` | nowy pusty plik „New File” (`create_new`/O_EXCL, kolejne „New File (1)”…); po utworzeniu zaznaczenie + monit o zmianę nazwy; undo (`UndoOp::Created`) |
| `win.duplicate` | `Ctrl+Shift+D` | duplikuje zaznaczenie obok oryginału jako `nazwa (copy).ext` / `(copy 2)` (rekurencyjnie, w tle; `file_ops::suffixed_name`); undo |
| `win.create-link` | — (menu kontekstowe) | symlink `nazwa (link)` w bieżącym katalogu wskazujący na absolutną ścieżkę; undo |
| `win.copy-path` / `win.copy-name` | `Ctrl+Shift+C` / — | ścieżki / nazwy zaznaczenia (rozdzielone `\n`) do schowka GDK; `copy-path` bez zaznaczenia kopiuje bieżący katalog |
| `win.copy-to` / `win.move-to` | — (menu kontekstowe) | `gtk::FileDialog::select_folder`, potem ta sama ścieżka (undo) co wklejanie / `move_paths_into` |
| `win.open-terminal` | `F4` | terminal w zaznaczonym folderze lub bieżącym katalogu; `Settings.terminal_command` (program + argumenty dzielone po spacjach, bez powłoki) albo autodetekcja: `$TERMINAL`, xdg-terminal-exec, kgx, gnome-terminal, ptyxis, foot, alacritty, kitty, wezterm, konsole, xfce4-terminal, xterm (`core/terminal.rs`) |
| `win.rename` | `F2` | zmiana nazwy; zaznacza tylko trzon nazwy bez ostatniego rozszerzenia (foldery i dotfile’e w całości; zakres w znakach, `core/rename_name.rs::stem_selection`) |
| `win.bulk-rename` | `Ctrl+F2` | masowa zmiana nazw: znajdź/zamień (opcjonalnie regex z `$1`, błąd inline blokuje Zastosuj) albo numeracja (start + liczba cyfr); wspólnie: zmiana wielkości liter trzonu (Keep/lower/UPPER/Title), prefiks i sufiks (przed rozszerzeniem); logika w `core/rename_name.rs`, jedna paczka undo |
| `win.delete` | `Delete` | do kosza |
| `win.delete-permanent` | `Shift+Delete` | trwałe usunięcie |
| `win.copy` / `win.cut` / `win.paste` | `Ctrl+C`/`X`/`V` | schowek wewnętrzny + publikacja w schowku systemowym (`x-special/gnome-copied-files`, `text/uri-list`, tekst); wklejanie preferuje pliki z cudzego schowka (`!is_local()`), parsowanie w `core/clipboard_fmt.rs` |
| `win.undo` / `win.redo` | `Ctrl+Z` / `Ctrl+Shift+Z`,`Ctrl+Y` | cofnij/ponów |
| `win.select-all` / `win.clear-selection` | `Ctrl+A` / `Escape` | zaznaczenie |
| `win.select-pattern` | `Ctrl+S` (menu kontekstowe) | „Select by Pattern”: globy rozdzielone `;` (`*`, `?`, `[a-z]`, bez rozróżniania wielkości liter, `core/glob.rs`) + opcja „Add to current selection”; działa na widocznej liście, toast z liczbą |
| `win.invert-selection` | `Ctrl+Shift+I` (menu kontekstowe) | odwraca zaznaczenie widocznych elementów |
| `win.select-same-type` | — (menu kontekstowe, aktywna przy dokładnie 1 zaznaczonym) | zaznacza widoczne elementy z tym samym rozszerzeniem (małe litery); dla folderu wszystkie foldery |
| `win.open` / `win.open-with` | — | otwórz / otwórz za pomocą |
| `win.refresh` | `F5` | odśwież |
| `win.properties` | `Alt+Return` | właściwości |
| `win.add-bookmark` | `Ctrl+D` | dodaj zakładkę |
| `win.toggle-starred` | — | oznacz/odznacz jako ulubione |
| `win.group-by` (stateful string: `none`/`date`) | — | grupowanie |
| `win.view-mode` (stateful string: `list`/`grid`) | `Ctrl+1` (lista) / `Ctrl+2` (siatka) | tryb widoku |
| `win.toggle-sidebar` | `F9` | pokaż/ukryj sidebar (też przycisk w nagłówku) |
| `win.compact-view` (stateful bool) | — | widok kompaktowy |
| `win.show-preview` (stateful bool) | `F3` | panel podglądu (F3, nie Spacja — Spacja zaznacza/aktywuje w liście i koliduje z type-ahead) |
| `win.col-type/permissions/owner/group` (stateful bool ×4) | — | opcjonalne kolumny |
| `win.show-hidden` (stateful bool, `Settings.show_hidden`) | `Ctrl+H` | pokaż/ukryj pliki ukryte (kropkowe); filtr w `AppState::populate_store`, dotyczy wszystkich kart |
| `win.folders-first` (stateful bool, `Settings.folders_first`, domyślnie true) | — | foldery przed plikami (sortery Name/Type/grupowanie) |
| `win.filter` | `Ctrl+F` | pasek filtra w folderze (`gtk::SearchBar`), podciąg bez rozróżniania wielkości liter; `Escape` / nawigacja czyści |
| `win.zoom-in` / `win.zoom-out` / `win.zoom-reset` | `Ctrl+Plus`,`Ctrl+=`,`Ctrl+NumPlus` / `Ctrl+-`,`Ctrl+NumMinus` / `Ctrl+0` (+ `Ctrl`+kółko myszy) | rozmiar ikon/miniatur (`Settings.zoom_level`, −2…+3) |
| `win.open-settings` | `Ctrl+,` | ustawienia |
| `win.connect-to-server` | — | GVfs mount |
| `win.organize-now` | — | uruchom Organize |
| `win.extract-archive` | — | rozpakuj zaznaczone archiwum |
| `win.compress` (parametr string: `zip`/`targz`/`7z`) | — | kompresja |
| `win.quick-open` | `Ctrl+K` | fuzzy search |
| `win.go-back` / `win.go-forward` | `Alt+←` / `Alt+→` (też przyciski myszy 8/9) | historia |
| `win.go-up` | `Alt+↑`, `Backspace` (tylko gdy fokus w widoku plików) | katalog nadrzędny |
| `win.go-home` | `Alt+Home` (+ przycisk Home na pasku) | katalog domowy |
| `win.focus-location` | `Ctrl+L` | przełącza breadcrumb na pole tekstowe, fokus + zaznaczenie (Tab = dopełnianie ścieżki) |
| `win.open-in-new-tab` | — (menu kontekstowe) | otwiera zaznaczony folder w nowej karcie |
| `win.custom-action` (parametr UINT64 = id) | — | uruchom Custom Action |
| `win.plugin-action` (parametr string = id pluginu.n) | — | **tylko pierwsza karta**: dispatcher akcji z pluginów |

### 6.3 Publiczne API `core/` (wybrane, kluczowe dla integracji)
Pełna lista sygnatur — patrz sekcja 4/kod źródłowy; najważniejsze punkty
wejścia z perspektywy warstwy `ui/`:
- `AppState::new(...) -> Self` — konstruktor (16 parametrów,
  `#[allow(clippy::too_many_arguments)]`).
- `AppState::{navigate_to, go_back, go_forward, go_up, current_dir,
  selected_paths, refresh}` — nawigacja.
- `AppState::{paste, move_paths_into, create_new_folder, delete_selected,
  rename_selected, bulk_rename}` — operacje na plikach.
- `AppState::{undo, redo, sync_undo_actions}` — undo/redo.
- `AppState::{extract_selected_archive, compress_selected}` — archiwa.
- `AppState::{search_quick_open, search_config_content, build_index_now}`
  — wyszukiwanie/indeksowanie.
- `AppState::{organize_now}` — organizacja.
- `core::file_ops::*` — prymitywy fs (patrz sekcja 4, pełna lista funkcji
  w raporcie z lektury kodu).
- `core::archive::{extract_zip, extract_tar, extract_7z, extract_rar,
  create_zip, create_tar_gz, create_7z}`.

### 6.4 Lua Plugin API (`api.*`, patrz `docs/plugin-api.md`, zweryfikowane
### względem `src/plugins/lua_backend.rs`)

Kontrakt pliku pluginu — musi zwrócić (`return`) tabelę:
```lua
return {
  name = "...", version = "...", description = "...",
  setup = function(api) ... end,   -- wymagane, reszta opcjonalna
}
```

| Funkcja | Opis |
|---|---|
| `api.log(message)` | log przez `tracing` |
| `api.current_dir()` | bieżący katalog |
| `api.selected_paths()` | zaznaczone ścieżki |
| `api.navigate(path)` | nawigacja |
| `api.refresh()` | odświeżenie widoku |
| `api.on(event_name, fn)` | rejestracja hooka: `"startup"`, `"dir-changed"`, `"files-deleted"`, `"files-pasted"`, `"file-renamed"` |
| `api.add_menu_action(label, fn)` | wpis w menu kontekstowym; `fn(ctx)` z `ctx.selected`/`ctx.dir` |
| `api.add_column(title, fn)` | własna kolumna; `fn(path) -> string`, musi być tania (wołana synchronicznie na każdy widoczny wiersz) |
| `api.confirm(heading, body, fn)` | natywny dialog potwierdzenia |
| `api.prompt(heading, initial, fn)` | natywny dialog z polem tekstowym |
| `api.read_file(path) -> contents \| nil, err` | odczyt, tylko zwykłe pliki, limit 1 MiB |
| `api.write_file(path, contents) -> true \| nil, err` | zapis synchroniczny |
| `api.spawn(program, args_table, fn)` | asynchroniczne uruchomienie procesu (timeout 30 s, stdout/stderr po maks. 1 MiB, `kill_on_drop`); `fn(code, stdout, stderr)` |

Rejestracja hooków/akcji menu/kolumn musi nastąpić **synchronicznie
wewnątrz `setup()`** — snapshot jest brany raz, zaraz po załadowaniu
wszystkich pluginów.

**Zawartość błędów jest w pełni izolowana**: błąd składni, brak `setup`,
błąd w `setup()`, powtarzający się błąd hooka (5× z rzędu → auto-wyłączenie
hooka) — nic z tego nie crashuje aplikacji ani nie blokuje innych pluginów;
panika Rust wewnątrz zamknięcia `create_function` jest konwertowana przez
`mlua` na błąd Lua przed odwinięciem stosu.

Weryfikacja zgodności dokumentacji z kodem: **`docs/plugin-api.md` jest w
pełni zgodny z implementacją** — jedyna zauważona rozbieżność to
`examples/plugins/demo.lua`, który mimo komentarza "exercising every
capability" **nie** demonstruje `api.prompt`, `api.read_file`,
`api.write_file`, `api.refresh`, `api.navigate` ani eventów `startup`/
`files-pasted`.

### 6.x Skróty klawiszowe i akcje aplikacji

Wszystkie akceleratory pochodzą z jednej tabeli `SHORTCUTS` w
`src/ui/shortcuts.rs` — ta sama tabela rejestruje je w aplikacji
(`shortcuts::register`) i buduje okno **Skróty klawiszowe**
(`adw::ShortcutsDialog`, sekcje Navigation/Tabs/Files/Selection/View/Search &
Tools), więc nie mogą się rozjechać (test jednostkowy pilnuje, że każda akcja
ma akcelerator i żaden nie występuje dwa razy).

| Akcja | Skrót | Opis |
|---|---|---|
| `app.show-shortcuts` | `F1`, `Ctrl+?` | okno skrótów (także w menu głównym) |
| `app.about` | — | okno „O programie” (`adw::AboutDialog`, GPL-3.0, menu główne) |
| `app.new-tab` / `app.close-tab` / `app.reopen-closed-tab` | `Ctrl+T` / `Ctrl+W` / `Ctrl+Shift+T` | karty |
| `app.next-tab` / `app.prev-tab` | `Ctrl+Tab`,`Ctrl+PgDn` / `Ctrl+Shift+Tab`,`Ctrl+PgUp` | przełączanie kart |
| `app.goto-tab(N)` | `Alt+1`…`Alt+8`, `Alt+9` = ostatnia | skok do karty |

Pozostałe skróty (`win.*`) opisano w tabeli powyżej. Karty mają tytuł =
nazwa katalogu i tooltip = pełna ścieżka, aktualizowane przy nawigacji
(`AppState::set_on_dir_changed`). Toasty po rozpakowaniu/kompresji mają
przycisk „Show” (`AppState::show_toast_with_reveal`) zaznaczający wynik.

---

## 7. Konfiguracja

### 7.1 Pliki na dysku (przez `directories::ProjectDirs::from("io.github.scplegion", "", "Loom")`)
| Plik/katalog | Lokalizacja (Linux) | Zawartość |
|---|---|---|
| `config.json` | `~/.config/Loom/config.json` | `Config` (patrz niżej), zapis atomowy przez `.tmp` + `rename` |
| `plugins/*.lua` | `~/.config/Loom/plugins/` | pliki pluginów, autoload przy starcie |
| `folder_state.db` | `~/.local/share/Loom/folder_state.db` | zapamiętany sort/group per folder |
| `index.db` | `~/.local/share/Loom/index.db` | treść zaindeksowanych plików config-podobnych |

### 7.2 Struktura `Config` (`src/core/config.rs`)
```rust
pub struct Config {
    version: u32,
    bookmarks: Vec<Bookmark>,             // { name, path, order }
    category_rules: Vec<CategoryRule>,    // { match_kind, color, icon, target_subfolder, ... }
    settings: Settings,
    next_rule_id: u64,
    custom_actions: Vec<CustomAction>,    // { name, command, enabled, order }
    next_custom_action_id: u64,
    starred: Vec<PathBuf>,
}

pub struct Settings {
    watcher_debounce_ms: u64,             // domyślnie 500
    use_smart_default_sort: bool,         // domyślnie true
    index_roots: Vec<PathBuf>,            // domyślnie: katalog domowy
    index_config_extensions: Vec<String>, // domyślnie: json,toml,yaml,yml,ini,conf,cfg,env
    index_max_config_bytes: u64,          // domyślnie 131072 (128 KiB)
    compact_view: bool,                   // domyślnie false
    disabled_plugins: Vec<String>,
    visible_columns: Vec<String>,         // "type"/"permissions"/"owner"/"group"
    network_history: Vec<String>,         // max 8, najnowszy pierwszy
    show_hidden: bool,                    // domyślnie false
    folders_first: bool,                  // domyślnie true
    zoom_level: i32,                      // −2…+3, domyślnie 0
    terminal_command: Option<String>,     // None = autodetekcja
    window_width: i32,                    // 0 = domyślny rozmiar (1000x700)
    window_height: i32,
    window_maximized: bool,               // zapisywane przy zamknięciu okna
    restore_session: bool,                // domyślnie true
    session_tabs: Vec<PathBuf>,           // katalogi otwartych kart przy zamknięciu
    session_active_tab: usize,
    theme: Option<String>,                // None = System Default; "system-accent"/"minimal"/"scp-legion"/id presetu/"custom:<id>"
    accent_color: Option<String>,         // "#rrggbb" dla trybu System Accent
    theme_follow_system: bool,            // domyślnie false
    theme_light: Option<String>,          // slot używany przy jasnym systemie
    theme_dark: Option<String>,           // slot używany przy ciemnym systemie
}
// + w Config: custom_themes: Vec<CustomTheme>, next_custom_theme_id: u64
// (wszystkie z #[serde(default)]; lista Settings powyżej nie jest kompletna)
```
Każde pole dodane po pierwszym wydaniu ma jawnie udokumentowane
`#[serde(default)]` — bez tego stare pliki `config.json` (bez tego pola)
przestałyby się parsować i cichcem resetowały bookmarki/reguły do
domyślnych. To świadomy, wielokrotnie powtarzany wzorzec w tym pliku.

### 7.3 Zmienne środowiskowe
- `RUST_LOG` — poziom logowania `tracing` (np. `RUST_LOG=info`). Bez
  wywołania `tracing_subscriber::fmt::init()` w `main.rs` (pierwsza linia
  `main()`) każde wywołanie `tracing::info!/warn!/error!` w całej aplikacji
  (włącznie z systemem pluginów) byłoby ciche.

### 7.4 Flagi CLI
Poza opcjonalną ścieżką startową (sekcja 6.1), QoL-owe skróty do katalogów
aplikacji (każdy tworzy katalog przez `create_dir_all`, jeśli jeszcze nie
istnieje — przydatne np. przy pierwszym `--plugins-dir`, zanim
`PluginManager::load_all` sam go utworzy):
- `--plugins-dir` — `~/.config/Loom/plugins` (`core::config::plugins_dir`)
- `--config-dir` — `~/.config/Loom` (`core::config::config_dir`)
- `--data-dir` — katalog danych `FolderDb`/`IndexDb` (`core::config::data_dir`)
- `--cache-dir` — katalog cache `PathIndexDb` (`core::config::cache_dir`)
- `-h`/`--help`, `-V`/`--version` — standardowe, kończą proces przed
  utworzeniem `adw::Application`.

Jeśli podano kilka flag/ścieżkę pozycyjną naraz, wygrywa ostatnia — bez
błędu o konflikcie.

---

## 8. Jak uruchomić

### 8.1 Wymagania systemowe
- Rust (edycja 2024 — świeży toolchain).
- Zainstalowane w systemie: GTK 4.22+ i libadwaita 1.9+ (deweloperskie
  wersje aplikacji były przypięte pod dokładnie te wersje, patrz komentarz
  w `Cargo.toml`) — biblioteki systemowe, nie Rust crates.
- Opcjonalnie: binarka `unrar` w `$PATH` — bez niej rozpakowywanie `.rar`
  zwróci czytelny błąd (funkcja działa, tylko brakuje zewnętrznego
  narzędzia).
- SQLite **nie jest wymagane systemowo** — `rusqlite` z feature `bundled`
  linkuje statycznie.
- Lua **nie jest wymagane systemowo** — `mlua` z feature `vendored`.

### 8.2 Build / uruchomienie
```bash
cargo build              # debug
cargo build --release    # release (LTO, codegen-units=1, strip)
cargo run                # uruchamia z katalogiem domowym jako startowym
cargo run -- /jakas/sciezka   # z konkretnym katalogiem startowym
RUST_LOG=info cargo run  # z logami
```
Binarka wynikowa: `loom` (`[[bin]] name = "loom"`,
`path = "src/main.rs"`).

### 8.3 Testy
```bash
cargo test                # 69 passed, 0 failed, 3 ignored (stan na dzień analizy)
```
Trzy testy są **świadomie `#[ignore]`d** (nie wchodzą w domyślny przebieg):
```bash
# benchmark realnego katalogu domowego (indexer.rs) — może potrwać
cargo test --bin loom -- --ignored --nocapture bench_build_index_against_home

# realny round-trip przez systemowy kosz (file_ops.rs)
cargo test --bin loom -- --ignored trash_round_trip

# realne montowanie sieciowe przez GVfs (network_locations.rs), dotyka ftp.gnu.org
cargo test -- --ignored network_locations
```
Testy są rozproszone po 12 plikach (`#[cfg(test)]` w: `app_state.rs`,
`archive.rs`, `file_ops.rs`, `undo.rs`, `indexer.rs`, `custom_actions.rs`,
`unix_users.rs`, `network_locations.rs`, `ui/bulk_rename_dialog.rs`,
`ui/connect_server_dialog.rs`, `ui/preview_pane.rs`, `ui/recent_dialog.rs`).
Testy w `ui/` są w większości testami czystej logiki pomocniczej (np.
`compute_new_names`, `record_network_history`, `highlight_text`), nie
testami widżetów GTK — jedyny wyjątek to `recent_dialog.rs`, który
faktycznie inicjalizuje GTK i czyta prawdziwy `recently-used.xbel`
(z bezpiecznym self-skipem w środowisku headless, nie `#[ignore]`).

### 8.4 Deploy
Brak zdefiniowanego procesu deploy/pakowania (brak `.desktop` file,
brak Flatpak manifestu, brak `.deb`/`.rpm` spec, brak instrukcji
instalacji) — projekt na obecnym etapie to wyłącznie źródło budowane
lokalnie przez `cargo`.

---

## 9. Stan projektu

### 9.1 Co jest skończone
- **19 commitów** (`2026-07-07` → `2026-07-23`), każdy odpowiadający
  jednej spójnej funkcji lub grupie funkcji (widoczne w `git log`).
- Wszystkie funkcje wymienione w sekcji 5 są w pełni zaimplementowane i
  zweryfikowane — brak w kodzie ani jednego `TODO`/`FIXME`/`unimplemented!`/
  `todo!` (potwierdzone przez `grep -rn` po całym `src/`).
- System pluginów Lua zaimplementowany **kompletnie wg 6-fazowego planu**
  (skeleton → eventy → menu actions → file/app API → custom columns →
  strona Ustawień) — wszystkie 6 faz obecne w kodzie, bez zaślepek.
- 69 przechodzących testów automatycznych + 3 świadomie pominięte
  (integracyjne/benchmarkowe) — `cargo test` przechodzi czysto.
- Dokument `docs/comparison.md` jest sam w sobie dowodem dojrzałości
  procesu: zawiera realnie zmierzone dane (startup latency, throughput
  indeksera) zamiast twierdzeń bez pokrycia.

### 9.2 Co jest WIP / świadomie niedokończone
- **Kompresja do `.rar`** — nigdy nie zostanie dodana (brak wolnego
  kodera RAR), udokumentowane jako trwałe ograniczenie, nie TODO.
- **System pluginów działa tylko na pierwszej karcie** okna (`is_first_tab`)
  — udokumentowane ograniczenie v1, nie ma go dla dodatkowych kart.
- **Kolumny pluginów i opcjonalne kolumny Type/Permissions/Owner/Group nie
  biorą udziału w sortowaniu ani grupowaniu** — świadomy zakres v1
  (`file_view.rs`).
- **"Organize now" nie ma dialogu konfliktów** — plik, którego cel już
  istnieje, jest pomijany (nigdy nadpisywany), a użytkownik dostaje toast
  „Skipped N file(s) that already exist". Kopiowanie/przenoszenie/wklejanie
  i DnD mają już pełny dialog konfliktów (sekcja 5.3); Organize go nie używa.
- **Split-pane / dual-pane view** — nieobecne (uczciwie zaznaczone w
  `docs/comparison.md` jako "wash", bo stock Nautilus też tego nie ma).
- **Directory-listing latency przy 100k+ wpisów** — nigdy nie zmierzona.
- **Stabilność w realnym, długotrwałym użyciu** — aplikacja nie była
  używana jako codzienny driver przez nikogo (wprost przyznane w
  `docs/comparison.md`).
- **Pełny audyt dostępności (czytnik ekranu, Orca)** — nie wykonany;
  zrobiono tooltipy i etykiety dostępności (`gtk::accessible::Property::Label`)
  na przyciskach ikon-only (toolbar, menu główne, przełącznik sidebara, View
  Options, pasek ścieżki) oraz Escape-to-close w dialogach.

### 9.3 Braki infrastrukturalne
- **Brak pliku `README.md`** w repozytorium (ten dokument częściowo to
  kompensuje).
- **Brak CI** — brak `.github/workflows`, brak jakiegokolwiek pliku
  `*.yml`/`*.yaml` konfigurującego pipeline w repo.
- **Brak pliku `.desktop`, ikony aplikacji, manifestu Flatpak** ani innego
  mechanizmu dystrybucji/pakowania.
- **Brak `LICENSE`** — nie znaleziono pliku licencji w repozytorium
  (`Cargo.toml` ma `publish = false`).
- `zbus` jest zadeklarowaną zależnością (D-Bus/UDisks2/NetworkManager),
  ale bezpośrednie wywołania D-Bus nie zostały odnalezione w kodzie
  `src/core` — obecna implementacja list dysków idzie przez `lsblk -J`
  (subprocess), nie przez UDisks2 na D-Bus mimo zadeklarowanej zależności.
  To nie błąd, ale warto to mieć na uwadze przy dalszym rozwoju
  (zależność wygląda na przygotowaną pod przyszłą funkcję, jeszcze
  niezaimplementowaną tą drogą).
