//! Program-wide translations (German + English) and language selection.
//!
//! Strings are declared once via the [`keys!`] macro which generates the
//! [`K`] key enum plus the lookup table. The active language is process-global
//! (`set_lang`), defaults to the OS language, and can be switched live from
//! the settings dialog.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::locale;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn toggle(self) -> Self {
        match self {
            Lang::De => Lang::En,
            Lang::En => Lang::De,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
        }
    }
}

/// User-facing language preference persisted in settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LangChoice {
    #[default]
    System,
    De,
    En,
}

impl LangChoice {
    /// Resolve against the detected OS language.
    pub fn resolve(self) -> Lang {
        match self {
            LangChoice::De => Lang::De,
            LangChoice::En => Lang::En,
            LangChoice::System => system_lang(),
        }
    }
}

/// Language implied by the OS regional settings.
pub fn system_lang() -> Lang {
    if locale::is_german() {
        Lang::De
    } else {
        Lang::En
    }
}

static ACTIVE_LANG: AtomicU8 = AtomicU8::new(0xFF); // 0xFF = unresolved

/// Install the active language (startup + live switching).
pub fn set_lang(lang: Lang) {
    ACTIVE_LANG.store(lang as u8, Ordering::Relaxed);
}

/// Active language; resolves lazily from the OS default before `set_lang`.
pub fn lang() -> Lang {
    match ACTIVE_LANG.load(Ordering::Relaxed) {
        0 => Lang::De,
        1 => Lang::En,
        _ => system_lang(),
    }
}

/// Translate `key` into the **active** language.
pub fn tr(key: K) -> &'static str {
    tr_in(lang(), key)
}

/// Translate `key` into an explicit language.
#[allow(clippy::match_same_arms)]
pub fn tr_in(lang: Lang, key: K) -> &'static str {
    let (de, en) = lookup(key);
    match lang {
        Lang::De => de,
        Lang::En => en,
    }
}

/// Translate and substitute each `{}` placeholder with the given arguments
/// in order.
pub fn trf(key: K, args: &[&str]) -> String {
    fill(tr(key), args)
}

/// One pass over the template, so that an argument which itself contains `{}`
/// (a window title, a path) is never taken for a placeholder.
fn fill(template: &str, args: &[&str]) -> String {
    let mut args = args.iter();
    let mut parts = template.split("{}");
    let mut text = parts.next().unwrap_or_default().to_string();
    for part in parts {
        text.push_str(args.next().copied().unwrap_or("{}"));
        text.push_str(part);
    }
    text
}

/// Declare every translatable string: `Key => ["deutsch", "english"]`.
macro_rules! keys {
    ($( $key:ident => [$de:expr, $en:expr $(,)?] ),* $(,)?) => {
        /// Translation keys.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[allow(dead_code)]
        pub enum K { $( $key ),* }

        const fn lookup(key: K) -> (&'static str, &'static str) {
            match key {
                $( K::$key => ($de, $en) ),*
            }
        }

        /// Every declared key, for the parity test below.
        #[cfg(test)]
        const ALL_KEYS: &[K] = &[ $( K::$key ),* ];
    };
}

keys! {
    // ------------------------------------------------ tabs & chrome
    TabProcesses => ["Prozesse", "Processes"],
    TabPerformance => ["Leistung", "Performance"],
    TabAppHistory => ["App-Verlauf", "App history"],
    TabStartup => ["Autostart von Apps", "Startup apps"],
    TabUsers => ["Benutzer", "Users"],
    TabDetails => ["Details", "Details"],
    TabServices => ["Dienste", "Services"],
    TabIo => ["E/A", "I/O"],
    SearchHint => [
        "Nach Name, Pfad, Herausgeber, Benutzer oder PID suchen",
        "Search by name, path, publisher, user or PID"
    ],
    // The main search box also matches window titles, hosted services and
    // command lines; a hint that never says so leaves them undiscovered.
    GlobalSearchHint => [
        "Name, Fenster, Dienst, Befehlszeile, Herausgeber oder PID suchen",
        "Search name, window, service, command line, publisher or PID"
    ],
    ClearSearch => ["Suche löschen", "Clear search"],
    Settings => ["Einstellungen", "Settings"],
    GatheringData => ["Sammle Daten…", "Gathering data…"],
    NoMatches => ["Keine Treffer für die aktuelle Suche", "No matches for the current search"],
    TrayOpen => ["TRusty Task Man öffnen", "Open TRusty Task Man"],
    TrayExit => ["TRusty Task Man beenden", "Exit TRusty Task Man"],

    // ------------------------------------------------ command bar
    RunNewTask => ["Neuen Task ausführen", "Run new task"],
    WindowsTaskManager => ["Windows-Task-Manager", "Windows Task Manager"],
    WindowsTaskManagerStarted => [
        "Windows-Task-Manager gestartet",
        "Windows Task Manager started"
    ],
    EndTask => ["Task beenden", "End task"],
    SwitchTo => ["Wechseln zu", "Switch to"],
    UntitledWindow => ["(Fenster ohne Titel)", "(Untitled window)"],
    EndTree => ["Struktur beenden", "End tree"],
    // Terminate without the graceful phase. Offered only where a graceful
    // phase exists, so no platform shows an entry that does nothing new.
    ForceKill => ["Sofort beenden", "Force kill"],
    EfficiencyMode => ["Effizienzmodus", "Efficiency mode"],
    GoToDetails => ["Gehe zu Details", "Go to details"],
    GoToServices => ["Gehe zu Dienst(en)", "Go to service(s)"],
    Expand => ["Erweitern", "Expand"],
    Collapse => ["Reduzieren", "Collapse"],
    ExpandAll => ["Alle erweitern", "Expand all"],
    CollapseAll => ["Alle reduzieren", "Collapse all"],
    ExpandedGroups => ["Aufgeklappte Gruppen", "Expanded groups"],
    ProcessTreeView => ["Prozessstruktur (Namensspalte)", "Process tree (Name column)"],
    RowSpacing => ["Zeilenabstand", "Row spacing"],
    RowDensityNormal => ["Normal", "Normal"],
    RowDensityCompact => ["Kompakt", "Compact"],
    RefreshNow => ["Jetzt aktualisieren (F5)", "Refresh now (F5)"],
    OpenFileLocation => ["Dateispeicherort öffnen", "Open file location"],
    CreateDumpFile => ["Speicherabbild erstellen", "Create dump file"],
    DumpMinimal => ["Minimal", "Minimal"],
    DumpMinimalTip => [
        "Minimales Speicherabbild mit Thread-Informationen und Datensegmenten",
        "Minimal dump with thread information and data segments"
    ],
    DumpLimited => ["Eingeschränkt", "Limited"],
    DumpLimitedTip => [
        "Eingeschränktes Speicherabbild mit vollständigem Arbeitsspeicher, ohne Handles oder Traces",
        "Limited dump with full process memory, without handle table or traces"
    ],
    DumpNormal => ["Normal", "Normal"],
    DumpNormalTip => [
        "Standard-Speicherabbild mit vollständigem Speicher, Handles, Threads und Modulen (Task-Manager-Standard)",
        "Standard dump with full memory, handles, threads, and modules (Task Manager standard)"
    ],
    DumpFull => ["Vollständig", "Full"],
    DumpFullTip => [
        "Vollständiges Speicherabbild mit allen Speicherbereichen, Tokens, Handles, Threads und Registern",
        "Comprehensive dump with all memory pages, tokens, handles, threads, and registers"
    ],
    Modules => ["Module", "Modules"],
    Threads => ["Threads", "Threads"],
    ColTid => ["TID", "TID"],
    ColCyclesDelta => ["Zyklen-Delta", "Cycles delta"],
    ColStartAddress => ["Startadresse", "Start address"],
    ColThreadState => ["Zustand", "State"],
    ColActivity => ["Aktivität", "Activity"],
    ColOriginThreadActivity => [
        "Aktivität hier gestarteter Threads",
        "Started-thread activity"
    ],
    ColOriginThreadCount => ["Hier gestartete Threads", "Threads started here"],
    ColCodeSamples => ["Code-Stichproben", "Code samples"],
    ColSampleShare => ["Stichprobenanteil", "Sample share"],
    ColThreadCount => ["Threads", "Threads"],
    ThreadStateInitialized => ["Initialisiert", "Initialized"],
    ThreadStateReady => ["Bereit", "Ready"],
    ThreadStateRunning => ["Läuft", "Running"],
    ThreadStateRunnable => ["Laufbereit", "Runnable"],
    ThreadStateStandby => ["Standby", "Standby"],
    ThreadStateTerminated => ["Beendet", "Terminated"],
    ThreadStateWaiting => ["Wartet", "Waiting"],
    ThreadStateSleeping => ["Schläft", "Sleeping"],
    ThreadStateStopped => ["Angehalten", "Stopped"],
    ThreadStateIdle => ["Leerlauf", "Idle"],
    ThreadStateParked => ["Geparkt", "Parked"],
    ThreadStateTransition => ["Übergang", "Transition"],
    ThreadStateDeferredReady => ["Verzögert bereit", "Deferred ready"],
    ThreadPrioNice => ["Nice", "Nice"],
    ThreadPrioIdle => ["Leerlauf", "Idle"],
    ThreadPrioLowest => ["Niedrigste", "Lowest"],
    ThreadPrioHighest => ["Höchste", "Highest"],
    ThreadPrioTimeCritical => ["Zeitkritisch", "Time critical"],
    ActivityRunning => ["Läuft", "Running"],
    ActivityRecent => ["Kürzlich", "Recent"],
    ActivityObserving => ["Beobachtung", "Observing"],
    ActivityObservingFor => ["Beobachtung {} s", "Observing {} s"],
    ActivityIdleFor => ["Ruht ≥ {} s", "Idle ≥ {} s"],
    ThreadRunningTip => [
        "Der Thread nutzte zum Zeitpunkt der letzten Messung einen Prozessor",
        "The thread was using a processor at the latest sample"
    ],
    ThreadRecentTip => [
        "Ausführung wurde zwischen den letzten Messungen beobachtet (innerhalb von {} s). Das bedeutet nicht, dass der Thread jetzt läuft",
        "Execution was observed between recent samples (within {} s). This does not mean the thread is running now"
    ],
    ActivityObservingTip => [
        "Zusammenhängende Aktivitätsdaten werden gesammelt: {} von {} s. Vor Abschluss des Zeitfensters wird kein Status abgeleitet",
        "Collecting contiguous activity evidence: {} of {} s. No status is inferred before the window is complete"
    ],
    ActivityObservingGapTip => [
        "Die Zähler haben sich über eine Messlücke hinweg verändert. Der genaue Zeitpunkt der letzten Ausführung ist unbekannt; die Beobachtung beginnt erneut",
        "Counters advanced across a sampling gap. The exact last run time is unknown, so activity observation restarted"
    ],
    ThreadIdleTip => [
        "Mindestens {} s lang wurde keine Ausführung beobachtet. Das ist kein Hinweis darauf, dass der Thread hängt",
        "No execution was observed for at least {} s. This is not evidence that the thread is hung"
    ],
    ThreadsSummary => [
        "{} Threads · {} laufend · {} kürzlich · {} ruhend · {} beobachtet",
        "{} threads · {} running · {} recent · {} idle · {} observing"
    ],
    ThreadEvidencePartial => [
        "Startadresse oder Zyklen für {} von {} Threads nicht verfügbar",
        "Start address or cycles unavailable for {} of {} threads"
    ],
    ThreadActivityUnknown => ["Aktivität unbekannt", "Activity unknown"],
    ThreadActivityUnknownTip => [
        "Für diesen Thread fehlen Kontextwechsel- und Zykluszähler; ohne diese Evidenz wird er nicht als ruhend bezeichnet",
        "This thread lacks context-switch and cycle evidence, so it is not reported as idle"
    ],
    ThreadActivityUnknownSummary => [
        "Für {} von {} Threads fehlt Planungsevidenz",
        "Scheduling evidence is unavailable for {} of {} threads"
    ],
    HideIdle => ["Ruhende ausblenden", "Hide idle"],
    ThreadStartAddressTip => [
        "Startadresse oder Zyklen sind auf dieser Plattform nicht verfügbar. Linux-procfs stellt weder die Einstiegsroutine eines Threads noch seine CPU-Zyklen bereit; auf Windows kann der Zugriff auf geschützte Threads verweigert werden",
        "The entry routine or CPU cycles are unavailable on this platform. Linux procfs exposes neither a thread entry routine nor per-thread CPU cycles; Windows can deny access to protected threads"
    ],
    ThreadNameTip => [
        "Thread-Name (comm) aus /proc/<pid>/task/<tid>/stat; Linux-procfs stellt keine Einstiegsroutine bereit",
        "Thread name (comm) from /proc/<pid>/task/<tid>/stat; Linux procfs does not expose a thread entry routine"
    ],
    ThreadCpuPercentTip => [
        "Anteil an allen logischen Prozessoren.\nAktuelle Messung: {}\nDurchschnitt seit Öffnen der Seite: {}",
        "Share of all logical processors.\nCurrent sample: {}\nAverage since the page opened: {}"
    ],
    ThreadCpuTimeTip => [
        "CPU-Zeit seit Erstellung des Threads: {}\nKernel: {}\nBenutzer: {}\nZyklen insgesamt: {}\nZyklen-Delta: {}",
        "CPU time since thread creation: {}\nKernel: {}\nUser: {}\nCycles total: {}\nCycles delta: {}"
    ],
    SampleAge => ["Vor {} s gemessen", "Sampled {} s ago"],
    SamplePausedAge => [
        "Angehalten · vor {} s gemessen",
        "Paused · sampled {} s ago"
    ],
    ModuleActivityTip => [
        "Dies beschreibt nur Threads, die in diesem Modul erzeugt wurden. Ein geladenes Hook- oder Overlay-Modul kann 0 Start-Threads haben, während sein Code auf Spiel- oder Render-Threads läuft",
        "This covers only threads created in this module. A loaded hook or overlay DLL can show 0 threads started here while its code runs on game or render threads"
    ],
    OriginThreadActivityHelp => [
        "Gezählt werden nur Threads, die in diesem Modul gestartet wurden. Injizierte Hooks und Overlays laufen typischerweise auf vorhandenen Spiel- oder Render-Threads",
        "Only threads started in this module are counted. Injected hooks and overlays typically execute on existing game or render threads"
    ],
    CodeSampleActivityHelp => [
        "Code-Stichproben zeigen, in welchem geladenen Modul der Prozessor ausgeführt wurde – unabhängig davon, wo ein Thread gestartet wurde. Sie sind eine Schätzung, keine exakte CPU-Zeit",
        "Code samples estimate which loaded module was executing, independently of where a thread started. They are sampled evidence, not exact CPU time"
    ],
    CodeSamplesLoading => ["Code-Stichproben werden geladen", "Loading code samples"],
    CodeSamplesMeasuring => [
        "Code-Stichproben werden gesammelt; das erste Messfenster ist noch nicht vollständig",
        "Collecting code samples; the first measurement window is not complete yet"
    ],
    CodeSamplesUnavailable => [
        "Code-Stichproben nicht verfügbar: {}",
        "Code samples unavailable: {}"
    ],
    CodeSamplesUnavailableNoDetail => [
        "Code-Stichproben nicht verfügbar",
        "Code samples unavailable"
    ],
    CodeSamplesPlatformUnsupported => [
        "Code-Stichproben benötigen eine Stichprobenquelle der Plattform (Windows-ETW-Systemprofil-Ereignisse oder die Linux-perf-Uhr); diese Plattform hat keine",
        "Code samples need a platform sampling source (Windows ETW system-profile events or the Linux perf clock); this platform has none"
    ],
    CodeSamplesDecodeFailed => [
        "Code-Stichproben erhalten, aber das Ereignisformat konnte nicht gelesen werden",
        "Code-sample records arrived, but their event format could not be decoded"
    ],
    CodeSamplesNoThreads => [
        "Code-Stichproben konnten keinem bekannten Ziel-Thread zugeordnet werden",
        "Code samples could not be attributed to a known target thread"
    ],
    CodeSamplesSummary => [
        "Code-Stichproben: {} Prozess-Stichproben in {} s · {} ohne bekannte Modulzuordnung",
        "Code samples: {} process samples in {} s · {} outside known modules"
    ],
    CodeSamplesSummaryLost => [
        "Code-Stichproben: mindestens {} Prozess-Stichproben in {} s · {} ohne bekannte Modulzuordnung · Erfassung meldet {} verlorene Ereignisse",
        "Code samples: at least {} process samples in {} s · {} outside known modules · the sampler reported {} lost events"
    ],
    CodeSamplesSummaryLossUnknown => [
        "Code-Stichproben: mindestens {} Prozess-Stichproben in {} s · {} ohne bekannte Modulzuordnung · Verlustzahl der Erfassung unbekannt",
        "Code samples: at least {} process samples in {} s · {} outside known modules · the sampler's loss count is unknown"
    ],
    CodeSamplesColumnTip => [
        "Anzahl der Ausführungsstichproben, deren Befehlszeiger in diesem Modul lag. Ein Messwert von 0 bedeutet nicht, dass das Modul dauerhaft inaktiv ist",
        "Number of execution samples whose instruction pointer fell in this module. A measured 0 does not mean the module stays inactive"
    ],
    CodeSamplesApproximateTip => [
        "Die Erfassung hat Ereignisse verworfen oder die Verlustzahl ist unbekannt. Angezeigte Stichprobenzahlen sind daher Untergrenzen; Anteile sind Näherungswerte",
        "The sampler dropped events or the loss count is unknown, so displayed sample counts are lower bounds and shares are approximate"
    ],
    CodeSamplesZeroTip => [
        "In diesem Messfenster traf keine Stichprobe dieses Modul. Wegen der Stichprobenfrequenz kann seltener Code zwischen den Messpunkten liegen",
        "No sample landed in this module during the measurement window. Sampling can miss infrequent code between samples"
    ],
    SampleShareTip => [
        "Anteil der dem Prozess zugeordneten Ausführungsstichproben, die in diesem Modul lagen",
        "Share of execution samples attributed to this process that fell in this module"
    ],
    ModuleThreadsLoading => ["Wird geladen", "Loading"],
    ModuleThreadsUnavailable => ["Nicht verfügbar", "Unavailable"],
    ModuleActivityUnknown => ["Unbekannt", "Unknown"],
    ModuleNoOwnThreads => ["Keiner hier gestartet", "None started here"],
    ModuleThreadsLoadingTip => [
        "Die Threadliste wird noch geladen; daher ist noch keine Modulzuordnung möglich",
        "The thread list is still loading, so module attribution is not available yet"
    ],
    ModuleThreadsUnavailableTip => [
        "Die neueste Threadliste konnte nicht geladen werden; eine aktuelle Modulzuordnung ist nicht möglich",
        "The newest thread list could not be loaded, so current module attribution is unavailable"
    ],
    ModuleUnknownStartsTip => [
        "Mindestens eine Thread-Startadresse ist nicht lesbar. Der Thread könnte in diesem Modul gestartet sein",
        "At least one thread start address is unavailable. The thread could have started in this module"
    ],
    ModuleThreadCountLowerBound => [
        "Mindestens diese Anzahl; weitere Thread-Startadressen sind nicht lesbar",
        "At least this many; more thread start addresses are unavailable"
    ],
    ModuleObservingTip => [
        "Mindestens ein in diesem Modul gestarteter Thread wird noch beobachtet; vor Abschluss des Zeitfensters lässt sich keine Aktivität ableiten",
        "At least one thread started in this module is still being observed, so no activity verdict is inferred before its window completes"
    ],
    ModuleIdleTip => [
        "Für jeden bekannten Thread, der in diesem Modul gestartet wurde, wurde mindestens im angezeigten Zeitraum keine Ausführung beobachtet. Code des Moduls auf anderen Threads ist nicht abgedeckt",
        "No execution was observed for every known thread started in this module during at least the displayed interval. Module code running on other threads is not covered"
    ],
    ModuleNoThreadsTip => [
        "Dieses Modul ist geladen, aber in ihm wurde kein Thread gestartet. Das ist bei injizierten Hooks und Overlays normal; ihr Code läuft auf vorhandenen Threads",
        "This module is loaded, but no thread was started in it. This is normal for injected hooks and overlays; their code runs on existing threads"
    ],
    ThreadActivityUnavailable => [
        "Threadaktivität nicht verfügbar: {}",
        "Thread activity unavailable: {}"
    ],
    ColProtocol => ["Protokoll", "Protocol"],
    ColLocalAddress => ["Lokale Adresse", "Local address"],
    ColRemoteAddress => ["Remoteadresse", "Remote address"],
    ColPort => ["Port", "Port"],
    ColConnState => ["Status", "State"],
    NoConnections => [
        "Dieser Prozess hat keine TCP- oder UDP-Endpunkte",
        "This process has no TCP or UDP endpoints"
    ],
    NoHostedServices => [
        "Dieser Prozess hostet keine Dienste",
        "This process hosts no services"
    ],
    ConnectionsPidTip => [
        "Die Verbindungstabellen kennen nur die PID; die Identität des Prozesses wird vor jeder Anzeige erneut geprüft",
        "The connection tables only know the PID; the process identity is re-checked before every update"
    ],
    UnloadModule => ["Modul entladen", "Unload module"],
    ModulesReadOnly => [
        "Die Modulliste ist auf dieser Plattform schreibgeschützt",
        "The module inventory is read-only on this platform"
    ],
    UnloadModuleConfirm => [
        "\"{}\" wirklich aus \"{}\" entladen?",
        "Unload \"{}\" from \"{}\"?"
    ],
    UnloadModuleWarning => [
        "Das erzwungene Entladen kann den Zielprozess sofort abstürzen lassen oder beschädigen. Nur zu Diagnosezwecken verwenden.",
        "Forced unloading can immediately crash or corrupt the target process. Use only for diagnostics."
    ],
    ModuleUnloadedMsg => ["Modul entladen: {}", "Module unloaded: {}"],
    ModuleStillMappedMsg => [
        "{} Referenzen freigegeben, aber {} wird noch verwendet und bleibt geladen",
        "Released {} references, but {} is still in use and remains loaded"
    ],
    ModuleBusy => ["Eine Modulaktion läuft bereits", "A module action is already running"],
    SelectModuleFirst => ["Zuerst ein Modul auswählen", "Select a module first"],
    // ------------------------------------------------ external influences
    TabInfluences => ["Einflüsse", "Influences"],
    ColOrigin => ["Herkunft", "Origin"],
    PinExternalModules => ["Externe Module oben anheften", "Pin external modules to top"],
    ProvenanceAppOwned => ["Anwendung", "Application"],
    ProvenanceSystem => ["System", "System"],
    ProvenanceSharedRuntime => ["Gemeinsame Laufzeit", "Shared runtime"],
    ProvenanceInjected => ["Extern/injiziert", "External/injected"],
    ReasonAppInitDLL => ["AppInit-DLL", "AppInit DLL"],
    ReasonIFEOVerifierDll => ["IFEO VerifierDll", "IFEO VerifierDll"],
    ReasonExternalDirectory => ["Externes Verzeichnis", "External directory"],
    ReasonUnsigned => ["Unsigniert", "Unsigned"],
    ReasonSignatureUnverified => ["Signatur nicht bestätigt", "Signature not verified"],
    ReasonNoOriginThreads => ["Keine eigenen Threads", "No origin threads"],
    ReasonKnownSuspiciousPath => ["Verdächtiger Pfad", "Suspicious path"],
    ReasonProxyDllSideload => ["Proxy-DLL-Sideloading", "Proxy DLL sideload"],
    ReasonNonMicrosoftSystemDll => ["Nicht-Microsoft-DLL im Systemverzeichnis", "Non-Microsoft DLL in system directory"],
    InfluencesVerdictHigh => ["Deutliche Anzeichen für einen Eingriff: {}", "Strong signs of interference: {}"],
    InfluencesVerdictReview => ["Prüfenswerte Einflüsse: {}", "Influences worth a look: {}"],
    InfluencesVerdictInfo => ["Nichts Auffälliges, nur übliche Einflüsse: {}", "Nothing suspicious, only common influences: {}"],
    InfluencesVerdictNone => ["Keine Einflüsse von außen gefunden", "No outside influences found"],
    InfluencesVerdictLimited => ["Nichts gefunden, aber nicht alles war prüfbar", "Nothing found, but not everything could be checked"],
    InfluencesVerdictCounts => ["Prüfungen ohne Befund: {} · unvollständig: {}", "Checks without findings: {} · incomplete: {}"],
    InfluencesCollecting => ["Prozess wird untersucht …", "Examining the process …"],
    InfluencesGroupPending => ["Wird geprüft", "Being checked"],
    InfluencesVerdictWaiting => ["Bisher nichts gefunden, der Prozess selbst ist noch nicht untersucht", "Nothing found so far; the process itself has not been examined yet"],
    InfluencesExamineTitle => ["Der Prozess selbst ist noch nicht untersucht", "The process itself has not been examined yet"],
    InfluencesExamineText => ["Dafür öffnet TaskMan diesen Prozess und teils auch andere laufende Programme und liest Speicher, Module und Threads. Verändert wird nichts. Anti-Cheat-Software kann das trotzdem für einen Cheat halten, also besser nicht ausführen, während ein Spiel damit läuft.", "For this, TaskMan opens this process, and sometimes other running programs, and reads memory, modules and threads. Nothing is changed. Anti-cheat software may still take it for a cheat, so better not run it while a game with anti-cheat is running."],
    InfluencesExamineButton => ["Prozess untersuchen", "Examine process"],
    InfluencesExamineDone => ["Der Prozess ist untersucht", "The process has been examined"],
    InfluencesExamineDoneText => ["Diese Ergebnisse gelten für den Zeitpunkt des Klicks und aktualisieren sich nicht von selbst.", "These results are from the moment of the click and do not update by themselves."],
    InfluencesExamineAgain => ["Erneut untersuchen", "Examine again"],
    InfluencesGroupWaiting => ["Noch nicht untersucht", "Not examined yet"],
    InfluencesCopyReport => ["Bericht kopieren", "Copy report"],
    InfluencesGroupHigh => ["Deutliche Anzeichen für einen Eingriff", "Strong signs of interference"],
    InfluencesGroupReview => ["Prüfenswert", "Worth a look"],
    InfluencesGroupInfo => ["Meist harmlos", "Usually harmless"],
    InfluencesGroupLimited => ["Nicht vollständig geprüft", "Not fully checked"],
    InfluencesGroupClean => ["Geprüft, kein Befund", "Checked, nothing found"],
    InfluencesAdminHint => ["Mit dem Core-Dienst (Einstellungen) oder mit Administratorrechten kann TaskMan mehr prüfen.", "With the core service (Settings) or administrator rights TaskMan can check more."],
    InfluencesStartedBy => ["Gestartet von", "Started by"],
    InfluencesActionModule => ["In Module zeigen", "Show in Modules"],
    InfluencesActionProcess => ["Prozess anzeigen", "Show process"],
    InfluencesMore => ["… und {} weitere", "… and {} more"],
    InfluencesLess => ["Weniger anzeigen", "Show less"],
    InfluencesLooksLike => ["vermutlich {}", "looks like {}"],
    InfluencesModulesUnavailable => ["Modulliste nicht verfügbar: {}", "Module list unavailable: {}"],
    InfluencesPathUnknown => ["Der Pfad der ausführbaren Datei ist unbekannt.", "The path of the executable is unknown."],
    InfluencesCheckModules => ["Fremde Module", "Foreign modules"],
    InfluencesCheckMemory => ["Code außerhalb von Modulen", "Code outside of modules"],
    InfluencesCheckThreads => ["Startadressen der Threads", "Thread start addresses"],
    InfluencesCheckDebugger => ["Debugger", "Debugger"],
    InfluencesCheckBreakpoints => ["Hardware-Haltepunkte", "Hardware breakpoints"],
    InfluencesCheckPatches => ["Veränderter Code in System-DLLs", "Changed code in system DLLs"],
    InfluencesCheckHandles => ["Speicherzugriff durch andere Programme", "Memory access by other programs"],
    InfluencesCheckOverlays => ["Overlay-Fenster", "Overlay windows"],
    InfluencesCheckVulkan => ["Vulkan-Layer", "Vulkan layers"],
    InfluencesCheckEnvironment => ["Umgebungsvariablen, die Code laden", "Environment variables that load code"],
    InfluencesCheckIfeo => ["Image File Execution Options (IFEO)", "Image File Execution Options (IFEO)"],
    InfluencesCheckGlobalDlls => ["AppInit- und AppCert-DLLs", "AppInit and AppCert DLLs"],
    InfluencesCheckSilentExit => ["Überwachung des Prozessendes", "Process exit monitoring"],
    InfluencesCheckCompat => ["Kompatibilitätsmodus", "Compatibility mode"],
    InfluencesModuleTitle => ["Fremdes Modul: {}", "Foreign module: {}"],
    InfluencesModuleText => ["Diese DLL gehört weder zum Programm noch zu Windows. Overlays, Shell-Erweiterungen und Virenscanner laden solche DLLs, unerwünschte Programme ebenso.", "This DLL belongs neither to the program nor to Windows. Overlays, shell extensions and antivirus software load such DLLs, and so does unwanted software."],
    InfluencesProxyTitle => ["DLL mit dem Namen einer System-DLL im Programmordner: {}", "DLL with the name of a system DLL in the program folder: {}"],
    InfluencesProxyText => ["Sie wird anstelle der Windows-DLL geladen. ReShade, Special K und Spiel-Mods arbeiten so, manche Schadprogramme auch.", "It is loaded in place of the Windows DLL. ReShade, Special K and game mods work this way, and so does some malware."],
    InfluencesSignedModulesTitle => ["Signierte Module anderer Programme: {}", "Signed modules of other programs: {}"],
    InfluencesSignedModulesText => ["Sie stammen von einem bestätigten Herausgeber und liegen außerhalb des Programmordners.", "They come from a verified publisher and lie outside the program folder."],
    InfluencesRowPath => ["Pfad", "Path"],
    InfluencesRowReason => ["Grund", "Reason"],
    InfluencesRowAddress => ["Adresse", "Address"],
    InfluencesHiddenPeTitle => ["Versteckt geladene Programmdatei im Speicher", "Program file loaded into memory in secret"],
    InfluencesHiddenPeText => ["Ausführbarer Speicher beginnt mit dem Kopf einer DLL oder EXE, die nicht als Modul bekannt ist. So sieht eine manuell eingeblendete DLL aus; auch Kopierschutz tut das.", "Executable memory starts with the header of a DLL or EXE that is not known as a module. This is what a manually mapped DLL looks like; copy protection does it too."],
    InfluencesReplacedTitle => ["Modul im Speicher ersetzt: {}", "Module replaced in memory: {}"],
    InfluencesReplacedText => ["Im Adressbereich dieses Moduls liegt ausführbarer Speicher, der nicht aus seiner Datei stammt.", "The address range of this module contains executable memory that does not come from its file."],
    InfluencesUnlistedTitle => ["Geladenes Programmabbild fehlt in der Modulliste", "Loaded image missing from the module list"],
    InfluencesUnlistedText => ["Die Datei ist ausführbar eingeblendet, der Prozess führt sie aber nicht als Modul. Manche Programme lesen Dateien so aus, eine versteckte DLL sieht ebenso aus.", "The file is mapped as executable code, but the process does not list it as a module. Some programs read files this way, and a hidden DLL looks the same."],
    InfluencesUnknownFile => ["unbekannte Datei", "unknown file"],
    InfluencesJitTitle => ["Zur Laufzeit erzeugter Code ({}): {} Bereiche, {}", "Code generated at run time ({}): {} regions, {}"],
    InfluencesJitText => ["Diese Laufzeitumgebung übersetzt Code im Speicher, das ist normal. Eingeschleuster Code ließe sich darin nicht unterscheiden.", "This runtime compiles code in memory, which is normal. Injected code could not be told apart from it."],
    InfluencesCodeTitle => ["Ausführbarer Speicher außerhalb von Modulen: {} Bereiche, {}", "Executable memory outside of modules: {} regions, {}"],
    InfluencesCodeText => ["Keine bekannte Laufzeitumgebung erklärt diesen Code. Hooks von Overlays, Kopierschutz und eingeschleuster Code sehen so aus.", "No known runtime explains this code. Hooks of overlays, copy protection and injected code look like this."],
    InfluencesRegionPrivate => ["privat", "private"],
    InfluencesRegionMapped => ["eingeblendet", "mapped"],
    InfluencesRegionWritable => ["beschreibbar", "writable"],
    InfluencesMemoryTruncated => ["Der Adressraum hat zu viele solche Bereiche, die Suche wurde abgebrochen.", "The address space has too many such regions; the search was stopped."],
    InfluencesThreadTitle => ["Thread startet in Speicher ohne Modul", "Thread starts in memory without a module"],
    InfluencesThreadText => ["Der Startcode des Threads gehört zu keinem Modul. So läuft eingeschleuster Code.", "The thread's start code belongs to no module. Injected code runs this way."],
    InfluencesThreadGoneTitle => ["Startadresse eines Threads gehört zu keinem Modul mehr", "Start address of a thread belongs to no module any more"],
    InfluencesThreadGoneText => ["An der Adresse liegt kein ausführbarer Code. Meist wurde die DLL entladen, die den Thread gestartet hat.", "There is no executable code at the address. Usually the DLL that started the thread has been unloaded."],
    InfluencesThreadRow => ["Thread {}", "Thread {}"],
    InfluencesThreadsUnknown => ["Threads ohne lesbare Startadresse: {}", "Threads without a readable start address: {}"],
    InfluencesDebuggerTitle => ["Ein Debugger ist angehängt", "A debugger is attached"],
    InfluencesDebuggerText => ["Er kann den Prozess anhalten, auslesen und verändern.", "It can stop, read and change the process."],
    InfluencesTracesTitle => ["Spuren eines Debuggers", "Traces of a debugger"],
    InfluencesTracesText => ["Der Prozess wurde unter einem Debugger gestartet oder hat Debug-Einstellungen aus der Registrierung. Zurzeit ist keiner angehängt.", "The process was started under a debugger or has debug settings from the registry. None is attached at the moment."],
    InfluencesRowSignals => ["Hinweise", "Signals"],
    InfluencesBreakpointTitle => ["Hardware-Haltepunkte gesetzt", "Hardware breakpoints set"],
    InfluencesBreakpointText => ["Debugger und manche Hooks setzen sie, um Code oder Daten zu überwachen.", "Debuggers and some hooks set them to watch code or data."],
    InfluencesRowThreads => ["Threads", "Threads"],
    InfluencesBreakpointsUnknown => ["Threads ohne lesbare Debug-Register: {}", "Threads without readable debug registers: {}"],
    InfluencesPatchForeignTitle => ["System-DLLs umgeleitet nach {}", "System DLLs redirected to {}"],
    InfluencesPatchOwnTitle => ["Das Programm hat System-DLLs für sich selbst umgeleitet", "The program redirected system DLLs for itself"],
    InfluencesPatchOutsideTitle => ["System-DLLs in Speicher ohne Modul umgeleitet", "System DLLs redirected to memory without a module"],
    InfluencesPatchUnknownTitle => ["Code von System-DLLs verändert", "Code of system DLLs changed"],
    InfluencesPatchText => ["Der Code im Speicher weicht von der Datei ab. Overlays, Virenscanner und Cheats fangen auf diese Weise Funktionsaufrufe ab.", "The code in memory differs from the file. Overlays, antivirus software and cheats intercept function calls this way."],
    InfluencesPatchOwnText => ["Das Ziel gehört zum Programm oder zu Windows. Browser schützen sich zum Beispiel so.", "The target belongs to the program or to Windows. Browsers protect themselves this way, for example."],
    InfluencesPatchSkipped => ["Nicht vergleichbar: {}", "Could not be compared: {}"],
    InfluencesPatchTruncated => ["Es gibt mehr Änderungen, als angezeigt werden.", "There are more changes than are shown."],
    InfluencesHandleWriteTitle => ["{} kann den Speicher dieses Prozesses verändern", "{} can change the memory of this process"],
    InfluencesHandleWriteText => ["Das Programm hält ein offenes Handle mit Schreibrechten. Launcher, Overlays und Virenscanner brauchen das, Cheats und Injektoren auch.", "The program holds an open handle with write access. Launchers, overlays and antivirus software need this, and so do cheats and injectors."],
    InfluencesHandleReadTitle => ["Programme mit Lesezugriff auf den Speicher: {}", "Programs that can read its memory: {}"],
    InfluencesHandleReadText => ["Systemmonitore und Overlays lesen auf diese Weise Messwerte aus.", "System monitors and overlays read their values this way."],
    InfluencesHandleOwnTitle => ["Eigene Programmteile oder der Starter mit Speicherzugriff: {}", "Its own parts or its launcher with memory access: {}"],
    InfluencesHandleOwnText => ["Ein Prozess behält das Handle auf Prozesse, die er gestartet hat.", "A process keeps the handle to processes it has started."],
    InfluencesHandlesUnchecked => ["Programme, deren Handles nicht lesbar waren: {}", "Programs whose handles could not be read: {}"],
    InfluencesOverlayTitle => ["Overlay-Fenster über diesem Prozess: {}", "Overlay windows on top of this process: {}"],
    InfluencesOverlayText => ["Die Fenster liegen immer im Vordergrund über dem Programm, ohne darin zu laufen.", "The windows always stay on top of the program without running inside it."],
    InfluencesOverlayClickTitle => ["Durchklickbares Overlay über dem ganzen Fenster: {}", "Click-through overlay across the whole window: {}"],
    InfluencesOverlayClickText => ["Es deckt das Fenster ab und lässt Mausklicks durch. Leistungsanzeigen tun das, externe Cheats auch.", "It covers the window and lets mouse clicks through. Performance displays do this, and so do external cheats."],
    InfluencesOverlayRow => ["deckt {} % ab", "covers {} %"],
    InfluencesNoTitle => ["(ohne Titel)", "(no title)"],
    InfluencesVulkanTitle => ["Vulkan-Layer in diesem Prozess: {}", "Vulkan layers in this process: {}"],
    InfluencesVulkanText => ["Vulkan lädt diese DLLs in jedes Vulkan-Programm. Die meisten sind Overlays oder Aufnahmeprogramme.", "Vulkan loads these DLLs into every Vulkan program. Most are overlays or recording programs."],
    InfluencesVulkanUnreadable => ["Nicht lesbare Layer-Beschreibungen: {}", "Unreadable layer manifests: {}"],
    InfluencesEnvironmentTitle => ["Umgebungsvariablen laden zusätzlichen Code", "Environment variables load additional code"],
    InfluencesEnvironmentText => ["Profiler und Entwicklerwerkzeuge setzen sie. Ohne ein solches Werkzeug sollten sie hier nicht stehen.", "Profilers and developer tools set them. Without such a tool they should not be here."],
    InfluencesIfeoDebuggerTitle => ["Windows startet ein anderes Programm anstelle von {}", "Windows starts another program in place of {}"],
    InfluencesIfeoDebuggerText => ["Der Registrierungseintrag „Debugger“ leitet jeden Start um. Werkzeuge ersetzen so Systemprogramme, Schadprogramme nutzen es ebenfalls.", "The registry entry \"Debugger\" redirects every start. Tools replace system programs this way, and malware uses it too."],
    InfluencesIfeoVerifierTitle => ["Prüf-DLLs für {} eingetragen", "Verifier DLLs registered for {}"],
    InfluencesIfeoVerifierText => ["Windows lädt diese DLLs beim Start in den Prozess. Der Application Verifier trägt sie ein.", "Windows loads these DLLs into the process when it starts. Application Verifier registers them."],
    InfluencesIfeoOtherTitle => ["Besondere Starteinstellungen für {}", "Special start settings for {}"],
    InfluencesIfeoOtherText => ["Die Registrierung ändert Debug- oder Schutzeinstellungen dieses Programms.", "The registry changes debug or protection settings of this program."],
    InfluencesRowFilter => ["Nur für", "Only for"],
    InfluencesAppInitTitle => ["AppInit-DLLs: laden in jedes Programm mit Fenstern", "AppInit DLLs: loaded into every program with windows"],
    InfluencesAppInitText => ["Ein alter Mechanismus, den heute kaum ein seriöses Programm nutzt.", "An old mechanism that hardly any reputable program uses today."],
    InfluencesAppInitOffTitle => ["AppInit-DLLs eingetragen, aber wirkungslos", "AppInit DLLs registered, but without effect"],
    InfluencesAppInitOffText => ["Windows beachtet sie nicht, solange Secure Boot eingeschaltet ist.", "Windows ignores them while Secure Boot is on."],
    InfluencesAppCertTitle => ["AppCert-DLLs: laden in Programme, die andere starten", "AppCert DLLs: loaded into programs that start others"],
    InfluencesAppCertText => ["Kaum ein seriöses Programm nutzt diesen Mechanismus.", "Hardly any reputable program uses this mechanism."],
    InfluencesSilentExitTitle => ["Beim Ende dieses Prozesses startet ein anderes Programm", "Another program starts when this process ends"],
    InfluencesSilentExitInfoTitle => ["Überwachung des Prozessendes eingetragen", "Process exit monitoring registered"],
    InfluencesSilentExitText => ["Die Registrierung (SilentProcessExit) legt das fest. Es dient der Fehlersuche, kann aber auch Programme heimlich starten.", "The registry (SilentProcessExit) sets this up. It is meant for troubleshooting, but can also start programs in secret."],
    InfluencesSilentExitInactive => ["Ohne GlobalFlag 0x200 ist der Eintrag wirkungslos.", "Without GlobalFlag 0x200 the entry has no effect."],
    InfluencesCompatTitle => ["Kompatibilitätsmodus eingestellt", "Compatibility mode set"],
    InfluencesCompatText => ["Windows verhält sich gegenüber diesem Programm anders, zum Beispiel wie eine ältere Version.", "Windows behaves differently towards this program, for example like an older version."],
    InfluencesCompatUser => ["Für diesen Benutzer", "For this user"],
    InfluencesCompatMachine => ["Für alle Benutzer", "For all users"],
    Copy => ["Kopieren", "Copy"],
    CopyPath => ["Pfad kopieren", "Copy path"],
    Properties => ["Eigenschaften", "Properties"],
    FileProperties => ["Dateieigenschaften", "File properties"],
    ProcessProperties => ["Prozesseigenschaften", "Process properties"],
    General => ["Allgemein", "General"],
    Statistics => ["Statistik", "Statistics"],
    PropCommandLine => ["Befehlszeile", "Command line"],
    PropParentProcess => ["Übergeordneter Prozess", "Parent process"],
    NonExistentProcess => ["Nicht vorhandener Prozess", "Non-existent process"],
    PropStarted => ["Gestartet", "Started"],
    PropPrivateWorkingSet => ["Privater Arbeitssatz", "Private working set"],
    PropWorkingSet => ["Arbeitssatz", "Working set"],
    PropSharedWorkingSet => ["Gemeinsamer Arbeitssatz", "Shared working set"],
    PropPeakWorkingSet => ["Max. Arbeitssatz", "Peak working set"],
    PropCommitSize => ["Commitgröße", "Commit size"],
    PropDiskRead => ["Datenträger lesen", "Disk read"],
    PropDiskWrite => ["Datenträger schreiben", "Disk write"],
    PropIoReadTotal => ["Gelesen gesamt", "Total read"],
    PropIoWriteTotal => ["Geschrieben gesamt", "Total written"],
    PropIoReads => ["Lesevorgänge", "Reads"],
    PropIoWrites => ["Schreibvorgänge", "Writes"],
    PropIoOther => ["Andere Vorgänge (IPC)", "Other (IPC)"],
    PropIoReadBytes => ["Gelesene Bytes", "Read bytes"],
    PropIoWriteBytes => ["Geschriebene Bytes", "Write bytes"],
    PropIoOtherBytes => ["Andere Bytes", "Other bytes"],
    PropIoReadDelta => ["Lesebytes-Delta", "Read bytes delta"],
    PropIoWriteDelta => ["Schreibbytes-Delta", "Write bytes delta"],
    PropIoOtherDelta => ["Andere-Bytes-Delta", "Other bytes delta"],
    PropIoTotalOps => ["E/A-Vorgänge gesamt", "Total I/O operations"],
    PropIoTotalBytes => ["E/A-Bytes gesamt", "Total I/O bytes"],
    PropIoTotalDelta => ["E/A-Delta gesamt", "Total I/O delta"],
    PropIoSectionDisk => ["Datenträger-E/A", "Disk I/O"],
    PropIoSectionIpc => ["Inter-Prozess-E/A (IPC)", "Inter-Process I/O (IPC)"],
    PropIoSectionTotal => ["E/A Gesamt", "Total I/O"],
    PropIoGraphRead => ["Lesen", "Read"],
    PropIoGraphWrite => ["Schreiben", "Write"],
    PropIoGraphOther => ["Sonstige / Inter-Prozess (IPC)", "Other / Inter-Process (IPC)"],
    PropIoOptions => ["Optionen", "Options"],
    PropIoShowOtherGraph => ["Inter-Prozess-Graph anzeigen", "Show inter-process I/O graph"],
    PropIoClearHistory => ["Verlauf zurücksetzen", "Clear history"],
    PropIoRateUnits => ["Rate (Bytes/s)", "Rate (Bytes/s)"],
    PropIoDeltaUnits => ["Delta pro Aktualisierung", "Delta per update"],
    PropIoOtherTooltip => [
        "Inter-Prozess-E/A umfasst Vorgänge und Übertragungen ohne physische Datenträger (Named Pipes, ALPC, Socket-Steuerung, IOCTLs).",
        "Inter-process I/O includes operations and transfers that do not target physical disks (named pipes, ALPC, socket controls, and IOCTLs)."
    ],
    PropIoOtherUnavailable => [
        "Nicht jeder Kernel meldet Steuervorgänge pro Prozess und die dabei bewegten Bytes. Wo der Zähler fehlt (Linux, macOS), bleibt der Wert unbekannt (—), statt eine erfundene Null zu zeigen.",
        "Not every kernel reports per-process control operations and the bytes they move. Where the counter does not exist (Linux, macOS), this stays unknown (—) instead of showing a fabricated zero."
    ],
    PropIoLastIoTooltip => [
        "Alter des letzten gemessenen Lese- oder Schreibzugriffs dieses Prozesses auf die Datei, gezählt ab dem Start der Dateiaufzeichnung. Eine Datei, die seither nicht gelesen oder geschrieben wurde, und eine Aufzeichnung, die Vorgänge nicht zeitlich einordnen kann, bleiben unbekannt (—).",
        "Age of this process's most recent measured read or write on this file, counted from when the file trace started. A file it has not touched since then, and a trace that cannot time transfers, both stay unknown (—)."
    ],
    PropIoFiles => ["Dateien", "Files"],
    PropIoFilesTooltip => [
        "Dateiliste erfasst offene Datei-Handles des Prozesses und deren Position. Prozess-E/A-Graphen oben erfassen alle E/A-Vorgänge (inklusive Netzwerk-Sockets, Pipes, IPC und kurzlebiger geschlossener Dateien).",
        "File list tracks open process file handles and handle positions. Process I/O graphs above track all process I/O (including network sockets, pipes, IPC, and closed temporary files)."
    ],
    PropIoNonFileNote => [
        "Aktive E/A ohne gelistete Dateien stammt aus Netzwerk-Sockets, Named Pipes, IPC oder kurzlebigen Dateien.",
        "Active I/O without listed files originates from network sockets, named pipes, IPC, or closed files."
    ],
    PropIoColFile => ["Datei", "File"],
    PropIoColOffset => ["Position", "Offset"],
    PropIoColRead => ["Gelesen", "Read"],
    PropIoColWritten => ["Geschrieben", "Written"],
    PropIoColTotal => ["Gesamt", "Total"],
    PropIoColSize => ["Größe", "Size"],
    PropIoColLastIo => ["Letzte E/A", "Last I/O"],
    PropIoDaysShort => ["T", "d"],
    PropIoHideClosed => ["Geschlossene ausblenden", "Hide closed"],
    PropIoHideClosedTooltip => [
        "Nur Dateien anzeigen, die der Prozess noch geöffnet hat. Die Summen zählen geschlossene Dateien weiterhin mit.",
        "Show only files the process still has open. The totals still include closed files."
    ],
    PropIoSearchPlaceholder => ["Dateien filtern...", "Filter files..."],
    PropIoNoFiles => ["Keine Datei-Aktivität für diesen Prozess erkannt", "No file activity detected for this process"],
    PropIoFilesUnavailable => ["Datei-Informationen nicht verfügbar", "File information unavailable"],
    PropIoPerFileNoTrace => [
        "Es läuft keine Ablaufverfolgung: erfordert Administratorrechte oder den installierten Dienst",
        "no trace is running: needs administrator rights or the installed service"
    ],
    PropIoPerFileUndelivered => [
        "Eine Ablaufverfolgung läuft, hat aber noch kein Dateiereignis geliefert",
        "a trace is running but has not delivered a file event yet"
    ],
    PropIoPerFileUndecodable => [
        "Dateiereignisse kamen an, konnten aber nicht dekodiert werden",
        "file events arrived but could not be decoded"
    ],
    PropIoPerFileKernelLoggerInUse => [
        "Eine andere Anwendung verwendet den NT-Kernel-Logger, daher kann die Datei-E/A nicht erfasst werden",
        "another application is using the NT Kernel Logger, so per-file I/O cannot be traced"
    ],
    PropIoEventsLost => ["Ereignisse verloren", "events lost"],
    PropIoCoverageSinceStart => ["Seit Prozessstart", "Since process start"],
    PropIoCoverageSinceTrace => [
        "Seit Beginn der Ablaufverfolgung",
        "Since tracing began"
    ],
    // `{}` are filled in order: files read, all read, files written, all written.
    PropIoFileShare => [
        "an Dateien {} von {} gelesen und {} von {} geschrieben, der Rest ging an Pipes, Geräte oder das Netzwerk",
        "files got {} of {} read and {} of {} written, the rest went to pipes, devices or the network"
    ],
    // Part of a file total the table can never show as a row: the tracer
    // counted the bytes but could not name the target, so the row sum beside
    // it looks broken unless the note says how much that is.
    PropIoFileShareUnnamed => [
        "Davon {} gelesen und {} geschrieben ohne Dateinamen (gelöschte oder unbenannte Datei oder durch ein Kapazitätslimit verworfen).",
        "{} read and {} written of it have no name (an unlinked or unnamed file, or a row a capacity limit dropped)."
    ],
    PropIoPathsDropped => ["Pfade verworfen", "paths dropped"],
    PropIoFileNamesCleared => ["Dateinamen verworfen", "file names cleared"],
    PropNetworkReceive => ["Netzwerk empfangen", "Network receive"],
    PropNetworkSend => ["Netzwerk senden", "Network send"],
    PropNetworkReceivedTotal => ["Empfangen gesamt", "Total received"],
    PropNetworkSentTotal => ["Gesendet gesamt", "Total sent"],
    PropGpuDedicated => ["Dedizierter GPU-Speicher", "Dedicated GPU memory"],
    PropGpuShared => ["Gemeinsamer GPU-Speicher", "Shared GPU memory"],
    PropService => ["Dienst", "Service"],
    PropUserSid => ["Benutzer-SID", "User SID"],
    ServiceHost => ["Diensthost", "Service Host"],
    Security => ["Sicherheit", "Security"],
    NoneWord => ["Keine", "None"],
    Permanent => ["dauerhaft", "permanent"],
    SecurityUnavailable => ["Sicherheitsinformationen nicht verfügbar", "Security information unavailable"],
    PropImageType => ["Abbildtyp", "Image type"],
    PropProtection => ["Schutz", "Protection"],
    PropCriticalProcess => ["Kritischer Prozess", "Critical process"],
    PropMitigationPolicies => ["Mitigationsrichtlinien", "Mitigation policies"],
    MitDep => ["Datenausführungsverhinderung (DEP)", "Data Execution Prevention (DEP)"],
    MitAslrBottomUp => ["ASLR: Bottom-up", "ASLR: bottom-up"],
    MitAslrForceRelocate => ["ASLR: Abbilder erzwingend verschieben", "ASLR: force image relocation"],
    MitAslrHighEntropy => ["ASLR: hohe Entropie", "ASLR: high entropy"],
    MitDynamicCode => ["Dynamischen Code verbieten", "Prohibit dynamic code"],
    MitStrictHandles => ["Strikte Handle-Prüfungen", "Strict handle checks"],
    MitExtensionPoints => ["Erweiterungspunkte deaktivieren", "Disable extension points"],
    MitCfg => ["Kontrollflusswächter (CFG)", "Control Flow Guard (CFG)"],
    MitCfgStrict => ["CFG: strikter Modus", "CFG: strict mode"],
    MitWin32k => ["Win32k-Systemaufrufe deaktivieren", "Disable Win32k system calls"],
    MitMicrosoftSigned => ["Nur von Microsoft signierte Abbilder", "Microsoft-signed images only"],
    MitStoreSigned => ["Nur Store-signierte Abbilder", "Store-signed images only"],
    MitFonts => ["Nicht-Systemschriftarten blockieren", "Block non-system fonts"],
    MitRemoteImages => ["Remote-Abbilder blockieren", "Block remote images"],
    MitLowLabelImages => ["Low-Integrity-Abbilder blockieren", "Block low-integrity images"],
    MitPreferSystem32 => ["System32-Abbilder bevorzugen", "Prefer System32 images"],
    MitChildProcesses => ["Untergeordnete Prozesse blockieren", "Block child-process creation"],
    MitCetShadowStack => ["CET-Benutzerschattenstapel", "CET user shadow stacks"],
    MitCetStrict => ["CET: strikter Modus", "CET: strict mode"],
    MitSehop => ["SEHOP", "SEHOP"],
    MitSideChannel => ["Seitenkanalisolierung", "Side-channel isolation"],
    MitPayload => ["Exploit-Nutzlastbeschränkungen", "Exploit payload restrictions"],
    SecCredentials => ["Anmeldeinformationen", "Credentials"],
    SecUidEuid => ["UID / Effektive UID", "UID / Effective UID"],
    SecGidEgid => ["GID / Effektive GID", "GID / Effective GID"],
    SecDumpable => ["Dumpable (ptrace)", "Dumpable (ptrace)"],
    SecOomScore => ["OOM-Score / Anpassung", "OOM score / adj"],
    SecSandboxing => ["Sandboxing & Isolierung", "Sandboxing & isolation"],
    SecSecurityLabel => ["Sicherheitslabel (LSM)", "Security label (LSM)"],
    SecSeccomp => ["Seccomp-Modus", "Seccomp mode"],
    SecNoNewPrivs => ["Keine neuen Privilegien (NoNewPrivs)", "No new privileges (NoNewPrivs)"],
    SecCgroup => ["Kontrollgruppe (cgroup)", "Control group (cgroup)"],
    SecCwd => ["Arbeitsverzeichnis", "Working directory"],
    SecRootDir => ["Wurzelverzeichnis", "Root directory"],
    SecCapabilities => ["Linux-Capabilities", "Linux capabilities"],
    SecCapEffective => ["Effektiv (CapEff)", "Effective (CapEff)"],
    SecCapPermitted => ["Erlaubt (CapPrm)", "Permitted (CapPrm)"],
    SecCapBounding => ["Begrenzung (CapBnd)", "Bounding (CapBnd)"],
    SecNamespaces => ["Namensräume", "Namespaces"],
    SecResourceLimits => ["Ressourcenlimits", "Resource limits"],
    SecSoftHardLimit => ["Soft / Hard", "Soft / Hard"],
    SecUnlimited => ["Unbegrenzt", "Unlimited"],
    OnlineSearch => ["Online suchen", "Search online"],
    CopyName => ["Namen kopieren", "Copy name"],
    Copied => ["Kopiert", "Copied"],
    OpenServicesApp => ["Dienste öffnen", "Open Services"],
    DisconnectUser => ["Trennen", "Disconnect"],
    SignOut => ["Abmelden", "Sign out"],
    SignOutConfirm => [
        "\"{}\" wird abgemeldet. Nicht gespeicherte Daten gehen verloren.",
        "\"{}\" will be signed out. Unsaved data will be lost."]
    ,
    EndProcessConfirm => [
        "\"{}\" (PID {}) wirklich beenden? Nicht gespeicherte Daten dieses Prozesses gehen verloren.",
        "End \"{}\" (PID {})? Unsaved data in this process will be lost."
    ],
    EndProcessesConfirm => [
        "{} Prozesse wirklich beenden? Nicht gespeicherte Daten dieser Prozesse gehen verloren.",
        "End {} processes? Unsaved data in these processes will be lost."
    ],
    EndProcessTreeConfirm => [
        "\"{}\" (PID {}) und alle untergeordneten Prozesse wirklich beenden? Nicht gespeicherte Daten gehen verloren.",
        "End \"{}\" (PID {}) and all descendant processes? Unsaved data will be lost."
    ],
    EndProcessTreesConfirm => [
        "{} Prozessbäume wirklich beenden? Nicht gespeicherte Daten dieser Prozesse gehen verloren.",
        "End {} process trees? Unsaved data in these processes will be lost."
    ],
    ForceKillConfirm => [
        "\"{}\" (PID {}) sofort beenden? Der Prozess erhält keine Gelegenheit mehr, Daten zu speichern.",
        "Force end \"{}\" (PID {})? The process gets no chance to save its data."
    ],
    ForceKillManyConfirm => [
        "{} Prozesse sofort beenden? Sie erhalten keine Gelegenheit mehr, Daten zu speichern.",
        "Force end {} processes? They get no chance to save their data."
    ],
    SelectedCount => ["{} ausgewählt", "{} selected"],
    ProcessesEndedToast => ["{} Prozesse beendet", "Ended {} processes"],
    BatchPartialFailure => [
        "{} von {} Aktionen abgeschlossen; erster Fehler: {}",
        "Completed {} of {} actions; first failure: {}"
    ],
    ProcessesEndedPartial => [
        "{} von {} Prozessen beendet",
        "Ended {} of {} processes"
    ],
    EfficiencyChangedCount => [
        "Effizienzmodus für {} Prozesse geändert",
        "Efficiency mode changed for {} processes"
    ],
    ProcessSuspendedToast => ["Prozess angehalten", "Process suspended"],
    ProcessResumedToast => ["Prozess fortgesetzt", "Process resumed"],
    ProcessesSuspendedToast => [
        "{} Prozesse angehalten",
        "Suspended {} processes"
    ],
    ProcessesResumedToast => [
        "{} Prozesse fortgesetzt",
        "Resumed {} processes"
    ],
    SelectAll => ["Alle auswählen", "Select all"],
    ManageUserAccounts => ["Benutzerkonten verwalten", "Manage user accounts"],
    EnableCmd => ["Aktivieren", "Enable"],
    DisableCmd => ["Deaktivieren", "Disable"],
    StartService => ["Starten", "Start"],
    StopService => ["Beenden", "Stop"],
    RestartService => ["Neu starten", "Restart"],

    // ------------------------------------------------ processes table
    ColName => ["Name", "Name"],
    ColStatus => ["Status", "Status"],
    ColCpu => ["CPU", "CPU"],
    ColMemory => ["Arbeitsspeicher", "Memory"],
    ColMemoryPrivateWs => [
        "Arbeitsspeicher (aktiver privater Arbeitssatz)",
        "Memory (active private working set)",
    ],
    ColMemoryRss => [
        "Arbeitsspeicher (RSS)",
        "Memory (RSS)",
    ],
    ColWorkingSet => [
        "Arbeitssatz (Speicher)",
        "Working set (memory)",
    ],
    ColPeakWorkingSet => [
        "Maximaler Arbeitssatz (Speicher)",
        "Peak working set (memory)",
    ],
    ColSharedWorkingSet => [
        "Gemeinsamer Arbeitssatz",
        "Memory (shared working set)",
    ],
    ColCommitSize => [
        "Zugesicherter Speicher",
        "Commit size",
    ],
    ColDisk => ["Datenträger-E/A", "Disk I/O"],
    ColNetwork => ["Netzwerk", "Network"],
    ColPid => ["PID", "PID"],
    ColUsername => ["Benutzername", "User name"],
    ColPlatform => ["Plattform", "Platform"],
    ColElevated => ["Heraufgestuft", "Elevated"],
    ColUac => ["UAC-Virtualisierung", "UAC virtualization"],
    ColGpuEngine => ["GPU-Modul", "GPU engine"],
    ColPublisher => ["Herausgeber", "Publisher"],
    ColType => ["Typ", "Type"],
    ColProcessName => ["Prozessname", "Process name"],
    TypeApp => ["App", "App"],
    TypeBackground => ["Hintergrundprozess", "Background process"],
    TypeWindows => ["Windows-Prozess", "Windows process"],
    TypeSystem => ["Systemprozess", "System process"],
    ColImpact => ["Startauswirkung", "Startup impact"],
    ColCpuTime => ["CPU-Zeit", "CPU time"],
    ColNotifications => ["Benachrichtigungen", "Notifications"],
    ColDescription => ["Beschreibung", "Description"],
    ColParentPid => ["Übergeordnete PID", "Parent PID"],
    ColSessionId => ["Sitzungs-ID", "Session ID"],
    ColImagePath => ["Abbildpfadname", "Image path name"],
    ColPageFaults => ["Seitenfehler/s", "Page faults/sec"],
    ColIoRead => ["E/A-Lesebytes", "I/O read bytes"],
    ColIoWrite => ["E/A-Schreibbytes", "I/O write bytes"],
    ColBaseAddress => ["Basisadresse", "Base address"],
    ColSize => ["Größe", "Size"],
    ColPath => ["Pfad", "Path"],
    ColGroup => ["Gruppe", "Group"],
    ColStartupType => ["Starttyp", "Startup type"],
    ColAccount => ["Konto", "Account"],
    GroupApps => ["Apps", "Apps"],
    GroupBackground => ["Hintergrundprozesse", "Background processes"],
    GroupWindows => ["Windows-Prozesse", "Windows processes"],
    GroupSystem => ["Systemprozesse", "System processes"],
    GroupUnknown => ["Nicht zugeordnet", "Unclassified"],
    ColGpu => ["GPU", "GPU"],
    UacUnknown => ["Unbekannt", "Unknown"],
    UacVirtualization => ["UAC-Virtualisierung", "UAC virtualization"],
    UacVirtualizationConfirm => [
        "UAC-Virtualisierung für {} ändern? Dies kann die Funktion des Prozesses beeinflussen.",
        "Change UAC virtualization for {}? This can affect how the process works."
    ],
    UacVirtualizationChanged => [
        "UAC-Virtualisierung geändert",
        "UAC virtualization changed"
    ],
    SelectColumns => ["Spalten auswählen…", "Select columns…"],
    ColumnRequired => ["Erforderlich", "Required"],
    MoveColumnUp => ["Spalte nach oben", "Move column up"],
    MoveColumnDown => ["Spalte nach unten", "Move column down"],
    NameColumnTreeHint => [
        "Klicken zum Sortieren — ein dritter Klick zeigt die Prozesshierarchie",
        "Click to sort — a third click shows the process tree"
    ],

    // ------------------------------------------------ statuses
    StRunning => ["Wird ausgeführt", "Running"],
    StSuspended => ["Angehalten", "Suspended"],
    StNotResponding => ["Nicht reagiert", "Not responding"],
    StEfficiencyMode => ["Effizienzmodus", "Efficiency mode"],
    StDisconnected => ["Getrennt", "Disconnected"],
    StIdle => ["Leerlauf", "Idle"],
    StConnected => ["Verbunden", "Connected"],
    StStartPending => ["Startet", "Starting"],
    StStopPending => ["Wird beendet", "Stopping"],
    StContinuePending => ["Wird fortgesetzt", "Resuming"],
    StPausePending => ["Wird angehalten", "Pausing"],
    StStopped => ["Beendet", "Stopped"],
    StUnknown => ["Unbekannt", "Unknown"],

    // ------------------------------------------------ startup types
    StartupBoot => ["Bootstart", "Boot"],
    StartupSystem => ["Systemstart", "System"],
    StartupAutomatic => ["Automatisch", "Automatic"],
    StartupManual => ["Manuell", "Manual"],
    StartupDisabled => ["Deaktiviert", "Disabled"],
    StartupCore => ["Core", "Core"],
    StartupDelayedSuffix => [" (Verzögerter Start)", " (Delayed Start)"],
    StartupTriggerSuffix => [" (Triggerstart)", " (Trigger Start)"],
    Yes => ["Ja", "Yes"],
    No => ["Nein", "No"],
    NotAllowed => ["Nicht zugelassen", "Not allowed"],
    DisabledWord => ["Deaktiviert", "Disabled"],
    EnabledWord => ["Aktiviert", "Enabled"],

    // ------------------------------------------------ details context menu
    Priority => ["Priorität", "Priority"],
    PrioRealtime => ["Echtzeit", "Realtime"],
    PrioHigh => ["Hoch", "High"],
    PrioAboveNormal => ["Über normal", "Above normal"],
    PrioNormal => ["Normal", "Normal"],
    PrioBelowNormal => ["Unter normal", "Below normal"],
    PrioLow => ["Niedrig", "Low"],
    SavePriorityForProgram => [
        "Priorität für dieses Programm speichern",
        "Save priority for this program"
    ],
    ChildProcessPriority => ["Unterprozess-Priorität", "Child process priority"],
    ChildPriorityInherit => [
        "Übergeordnete Priorität erben",
        "Inherit parent priority"
    ],
    ChildPriorityReset => ["Auf Normal zurücksetzen", "Reset to Normal"],
    ChildPriorityOverride => ["Festlegen auf…", "Override to…"],
    ChildPriorityNone => ["Keine Unterprozess-Richtlinie", "No child policy"],
    ChildProcessCoreType => ["Unterprozess-Kerntyp", "Child process core type"],
    ChildCoreTypeInherit => [
        "Kerntyp des übergeordneten Prozesses erben",
        "Inherit parent core type"
    ],
    ChildCoreTypeReset => ["Auf Beide zurücksetzen", "Reset to Both"],
    ChildCoreTypeOverride => ["Festlegen auf…", "Override to…"],
    ChildCoreTypeNone => [
        "Keine Unterprozess-Kerntyp-Richtlinie",
        "No child core type policy"
    ],
    SetAffinity => ["Affinität festlegen…", "Set affinity…"],
    SaveAffinityForProgram => [
        "Affinität für dieses Programm speichern",
        "Save affinity for this program"
    ],
    SaveRuleNeedsPath => [
        "Nur für Prozesse mit bekanntem Abbildpfad verfügbar",
        "Available only when the process image path is known"
    ],
    ProcessorCores => ["Prozessorkerne", "Processor cores"],
    CoreTypeBoth => ["Beide (Standard)", "Both (default)"],
    CoreTypePerformance => ["Nur Performance-Kerne", "Performance cores only"],
    CoreTypeEfficiency => ["Nur Effizienz-Kerne", "Efficiency cores only"],
    CoreTypeForceAll => [
        "Alle Kerne erzwingen (kein EcoQoS)",
        "Force all cores (no EcoQoS)"
    ],
    SaveCoreTypeForProgram => [
        "Kerntyp für dieses Programm speichern",
        "Save core type for this program"
    ],
    SuspendProc => ["Anhalten", "Suspend"],
    ResumeProc => ["Fortsetzen", "Resume"],
    AffinityTitle => ["Prozessoraffinität — PID", "Processor affinity — PID"],
    AffinityWarn => ["Mindestens ein Prozessor muss ausgewählt sein.", "At least one processor must be selected."],
    DeselectAll => ["Alle abwählen", "Deselect all"],
    Apply => ["Übernehmen", "Apply"],
    Cancel => ["Abbrechen", "Cancel"],
    Close => ["Schließen", "Close"],
    ClearAllToasts => ["Alle schließen", "Clear all"],
    Ok => ["OK", "OK"],
    Reset => ["Zurücksetzen", "Reset"],
    Browse => ["Durchsuchen…", "Browse…"],

    // ------------------------------------------------ run dialog
    RunDialogTitle => ["Neuen Task ausführen", "Create new task"],
    RunPrompt => ["Name des Programms, Ordners oder Dokuments:", "Type the name of a program, folder or document:"],
    RunHint => ["z. B. notepad", "e.g. notepad"],
    RunPromptLinux => ["Programm und Argumente:", "Program and arguments:"],
    RunHintLinux => ["z. B. firefox --private-window", "e.g. firefox --private-window"],
    RunElevated => [
        "Mit erhöhten Rechten ausführen",
        "Run with elevated privileges"
    ],
    StartedToast => ["Gestartet:", "Started:"],
    LaunchFailed => ["Starten fehlgeschlagen", "Failed to launch"],

    // ------------------------------------------------ settings dialog
    DesignHeading => ["Design", "Appearance"],
    ThemeSystem => ["System", "System"],
    ThemeLight => ["Hell", "Light"],
    ThemeDark => ["Dunkel", "Dark"],
    UpdateSpeedHeading => ["Aktualisierungsgeschwindigkeit", "Update speed"],
    SpdHigh => ["Hoch (0,5 s)", "High (0.5 s)"],
    SpdNormal => ["Normal (1 s)", "Normal (1 s)"],
    SpdTwoSeconds => ["2 s", "2 s"],
    SpdLow => ["Niedrig (4 s)", "Low (4 s)"],
    SpdPaused => ["Angehalten", "Paused"],
    GraphWindowLabel => ["Diagrammfenster:", "Graph window:"],
    DefaultStartPageLabel => ["Startseite:", "Default start page:"],
    ProcessViewLabel => ["Prozessansicht:", "Process view:"],
    CpuGraphOverall => ["Gesamtauslastung", "Overall utilization"],
    ChangeGraphTo => ["Diagramm ändern zu", "Change graph to"],
    GpuAllEngines => ["Alle Engines", "All engines"],
    GpuMultiEngine => ["Mehrere Engines (2×2)", "Multiple engines (2×2)"],
    // A graph slot for an engine this adapter never reported charts the
    // overall view instead of a fabricated zero; the caption is the only
    // place that says so.
    GpuEngineNotReported => [
        "{} — nicht gemeldet, zeigt die Gesamtauslastung",
        "{} — not reported, showing overall utilization",
    ],
    CpuGraphLogical => ["Logische Prozessoren", "Logical processors"],
    ShowKernelTimes => ["Kernelzeiten anzeigen", "Show kernel times"],
    MinShort => ["Min.", "min"],
    ScaleLabel => ["Skalierung:", "Scale:"],
    TextSmoothingLabel => ["Schriftglättung:", "Font smoothing:"],
    SmoothingSharp => ["Scharf", "Sharp"],
    SmoothingStandard => ["Standard", "Standard"],
    SmoothingSmooth => ["Weich", "Smooth"],
    TextSmoothingHint => [
        "Subpixel-Darstellung (ClearType/LCD) wird verwendet, wenn Anzeige und Plattform sie unterstützen; andernfalls wird der Text in Graustufen geglättet.",
        "Sub-pixel rendering (ClearType/LCD) is used when the display and platform support it; otherwise text is grayscale anti-aliased."
    ],
    MicaTitlebarLabel => ["Mica-Titelleiste", "Mica title bar"],
    MicaSidebarLabel => ["Mica-Seitenleiste", "Mica sidebar"],
    MicaHeaderLabel => [
        "Mica-Seitenkopf (Aktionsleiste)",
        "Mica page header (command bar)"
    ],
    MicaContentLabel => ["Mica-Inhaltsbereich", "Mica content area"],
    MicaTitlebarHint => [
        "Zeigt den Windows-11-Mica-Effekt in den ausgewählten Bereichen. Erfordert Windows 11 (22621+) und aktivierte Transparenzeffekte.",
        "Shows the Windows 11 Mica material in the selected areas. Requires Windows 11 (22621+) and enabled Transparency effects."
    ],
    AccentColorLabel => ["Akzentfarbe:", "Accent color:"],
    AccentColorCustom => ["Benutzerdefiniert", "Custom"],
    AccentColorReset => ["Standardblau", "Default blue"],
    AccentColorHint => [
        "Färbt Hervorhebungen und die Auslastungszellen in den Tabellen (wie im Windows-11-Task-Manager).",
        "Colors highlights and the usage heat-map cells in tables (matching Windows 11 Task Manager)."
    ],
    CpuPerProcessUnavailable => [
        "Für diesen Prozess ließ sich im Messfenster kein CPU-Anteil ermitteln.",
        "No CPU share could be attributed to this process in the sampling window."
    ],
    NetPerProcessUnavailable => [
        "Netzwerk pro Prozess benötigt Administratorrechte (ETW-Sitzung).",
        "Per-process network needs administrator rights (ETW session)."
    ],
    DiskPerProcessUnavailable => [
        "Die aktive Datenträgerzeit pro Prozess benötigt Administratorrechte (ETW-Sitzung).",
        "Per-process disk active time needs administrator rights (ETW session)."
    ],
    GpuPerProcessUnavailable => [
        "Für diesen Prozess melden die GPU-Leistungsindikatoren keinen Wert.",
        "The GPU performance counters report no value for this process."
    ],
    ColDiskActivity => ["Aktive Datenträgerzeit", "Disk active time"],
    ColIoOps => ["E/A-Vorgänge/s", "I/O operations/s"],
    ColHardFaults => ["Harte Seitenfehler/s", "Hard faults/s"],
    DiskActivityTooltip => [
        "Anteil dieses Prozesses an der gemessenen Zugriffszeit der Datenträger. Gemessen an den Datenträgerereignissen selbst - nicht an den E/A-Bytes, die auch aus dem Cache bedient werden.",
        "This process's share of the disks' measured busy time. Measured from the disk events themselves - not from the I/O byte counters, which also count reads the cache served."
    ],
    RenderModeLabel => ["Grafikausgabe:", "Graphics:"],
    RenderBackendActive => [
        "Aktiv: {}. Änderungen gelten ab dem nächsten Start.",
        "Active: {}. Changes apply on restart."
    ],
    RestartRequired => [
        "Wird beim nächsten Start übernommen.",
        "Takes effect at the next start."
    ],
    LanguageLabel => ["Sprache:", "Language:"],
    AlwaysOnTop => ["Immer im Vordergrund", "Always on top"],
    CloseToTray => [
        "Beim Schließen in den Infobereich minimieren",
        "Close to the notification area"
    ],
    StartWithSystem => [
        "Bei der Systemanmeldung starten",
        "Start at system login"
    ],
    SaveConfigAuto => [
        "Einstellungen automatisch in config.ini speichern",
        "Save settings automatically to config.ini"
    ],
    RememberWindow => [
        "Fenstergröße und -position merken",
        "Remember window size and position"
    ],
    ColumnsHeading => ["Spaltenbreiten zurücksetzen", "Column widths"],
    ResetColWidths => ["Standardbreiten", "Default widths"],
    ColWidthsResetToast => ["Spaltenbreiten zurückgesetzt", "Column widths reset"],
    ElevatedHeading => ["Erhöhte Rechte", "Elevated privileges"],
    ElevatedRunning => [
        "Mit erhöhten Rechten ausgeführt.",
        "Running with elevated privileges."
    ],
    ElevatedNotRunning => [
        "Ohne erhöhte Rechte ausgeführt; Aktionen für geschützte Prozesse können eingeschränkt sein.",
        "Running without elevated privileges; actions on protected processes may be limited."
    ],
    ElevatedViaService => [
        "Ohne Root-Rechte ausgeführt; Aktionen für geschützte Prozesse und Dienste übernimmt der installierte Dienst von TRusty Task Man.",
        "Running without root; actions on protected processes and services are carried out by the installed TRusty Task Man service."
    ],
    RestartElevated => ["Mit erhöhten Rechten neu starten", "Restart with elevated privileges"],
    ElevatedUnknown => [
        "Status der erhöhten Rechte unbekannt.",
        "Elevation status unknown."
    ],
    StartElevated => [
        "Immer mit erhöhten Rechten starten",
        "Always start with elevated privileges"
    ],
    CoreServiceHeading => ["Core-Dienst von TRusty Task Man", "TRusty Task Man core service"],
    CheckingAdvancedState => ["Status wird geprüft…", "Checking status…"],
    CoreServiceNotInstalled => [
        "Nicht installiert. Geschützte Aktionen verwenden bei Bedarf weiterhin die Benutzerrechte oder UAC.",
        "Not installed. Protected actions continue to use the user token or UAC when needed."
    ],
    CoreServiceStopped => ["Installiert, aber beendet.", "Installed but stopped."],
    CoreServiceIntegrityFailed => [
        "Installiert, aber die Integritätsprüfung ist fehlgeschlagen: Die installierten Dateien passen nicht mehr zur Manifest-Datei des Diensts. 'Reparieren' stellt die gepinnte Installation wieder her.",
        "Installed, but the integrity check failed: the installed files no longer match the service manifest. 'Repair' restores the pinned installation."
    ],
    CoreServiceStarting => ["Wird gestartet…", "Starting…"],
    CoreServiceRunning => [
        "Aktiv (Version {}). Die Oberfläche kann ohne Administratorrechte bleiben.",
        "Active (version {}). The GUI can remain unelevated."
    ],
    CoreServiceDegraded => ["Dienstproblem: {}", "Service problem: {}"],
    CoreServiceForeignClient => [
        "Der Dienst läuft, aber dieses Programm ist nicht die installierte Kopie — der Dienst akzeptiert nur den geschützten Installationsort, etwa nach einem Neubau oder beim Start aus dem Build-Ordner. 'Reparieren' installiert diese Version, 'Wechseln' startet die installierte Kopie.",
        "The service is running, but this TRusty Task Man executable is not the installed copy — the service only accepts the protected install location, e.g. after a rebuild or when started from a build folder. 'Repair' installs this build; 'Switch' starts the installed copy."
    ],
    CoreServiceSwitchRequested => [
        "Wechsle zur installierten Kopie…",
        "Switching to the installed copy…"
    ],
    CoreServiceRepairSwitchRequested => [
        "Installiere diese Version; wechsle danach zur installierten Kopie…",
        "Installing this build; switching to the installed copy afterwards…"
    ],
    InstallCoreService => ["Core-Dienst installieren…", "Install core service…"],
    RepairCoreService => ["Core-Dienst reparieren…", "Repair core service…"],
    SwitchToInstalledCoreService => [
        "Zur installierten Kopie wechseln…",
        "Switch to installed copy…"
    ],
    RemoveCoreService => ["Core-Dienst entfernen…", "Remove core service…"],
    AdvancedHeading => ["Erweitert", "Advanced"],
    ReplaceTaskManager => [
        "Windows Task-Manager ersetzen",
        "Replace Windows Task Manager"
    ],
    ReplaceTaskManagerHint => [
        "Übernimmt die Taskleisten-Schaltfläche „Task-Manager“, Win+X und Strg+Umschalt+Esc (via IFEO-Registrierung; benötigt Administratorrechte).",
        "Overrides the taskbar Task Manager button, Win+X, and Ctrl+Shift+Esc (via IFEO registry key; requires administrator approval)."
    ],
    TmIntegrationRequested => [
        "Task-Manager-Integration angefordert",
        "Task Manager integration requested"
    ],
    TmRegistrationMissing => [
        "Strg+Umschalt+Esc zeigt auf einen Taskman, der nicht mehr existiert, und öffnet derzeit gar nichts.",
        "Ctrl+Shift+Esc points at a Taskman that no longer exists and currently opens nothing."
    ],
    TmRegistrationForeign => [
        "Eine andere Taskman-Installation ist für Strg+Umschalt+Esc registriert.",
        "Another Taskman installation is registered for Ctrl+Shift+Esc."
    ],
    TmStaleRepairToast => [
        "Strg+Umschalt+Esc zeigt auf einen Taskman, der nicht mehr existiert. In den Einstellungen reparieren.",
        "Ctrl+Shift+Esc points at a Taskman that no longer exists. Open Settings to repair it."
    ],
    TmRepairButton => ["Reparieren", "Repair"],
    TmReplacedByOther => [
        "Der Task-Manager wird derzeit von einer anderen Anwendung ersetzt: {}",
        "Another application currently replaces Task Manager: {}"
    ],
    CoreServiceInstallRequested => [
        "Dienstinstallation angefordert. TRusty Task Man danach schließen und neu öffnen; der geschützte Start erfolgt automatisch.",
        "Service installation requested. Close and reopen TRusty Task Man afterward; the protected copy starts automatically."
    ],
    CoreServiceRemoveRequested => [
        "Dienstentfernung angefordert",
        "Service removal requested"
    ],
    RelaunchElevatedToast => [
        "Neustart mit Administratorrechten…",
        "Restarting with administrator privileges…"
    ],

    // ------------------------------------------------ startup tab
    LastBiosTime => ["Letzte BIOS-Zeit:", "Last BIOS time:"],
    SecondsSuffix => ["Sekunden", "seconds"],
    ImpactNone => ["Keine", "None"],
    ImpactLow => ["Niedrig", "Low"],
    ImpactMedium => ["Mittel", "Medium"],
    ImpactHigh => ["Hoch", "High"],
    ImpactMeasuredTip => [
        "Gemessen beim letzten Systemstart: {} CPU-Zeit, {} Datenträger-E/A",
        "Measured during the last system start: {} CPU time, {} disk I/O"
    ],
    ImpactUnknown => ["Nicht gemessen", "Not measured"],
    StartupUnavailable => ["Autostart nicht verfügbar: {}", "Startup apps unavailable: {}"],
    PropCommand => ["Befehl:", "Command:"],
    PropLocation => ["Speicherort:", "Location:"],

    // ------------------------------------------------ advanced autoruns view
    AutorunsAdvanced => ["Erweitert", "Advanced"],
    AutorunsBasic => ["Standard", "Basic"],
    AutorunsUnavailable => [
        "Erweiterte Autostart-Ansicht nicht verfügbar: {}",
        "Advanced autoruns view unavailable: {}"
    ],
    AutorunsHideMicrosoft => ["Microsoft ausblenden", "Hide Microsoft"],
    AutorunsHideWindows => ["Windows ausblenden", "Hide Windows"],
    AutorunsHideMicrosoftTip => [
        "Einträge mit gültiger Microsoft-Signatur ausblenden",
        "Hide entries with a valid Microsoft signature"
    ],
    AutorunsHideWindowsTip => [
        "Einträge ausblenden, deren Datei im Windows-Ordner liegt",
        "Hide entries whose file is in the Windows folder"
    ],
    AutorunsVerifying => ["Signaturen werden geprüft…", "Verifying signatures…"],
    AutorunsWhyRequired => [
        "Ohne diesen Eintrag startet Windows nicht, ist keine Anmeldung möglich oder funktioniert TaskMan nicht",
        "Windows cannot start or sign you in, or TaskMan cannot work, without this entry"
    ],
    AutorunsWhyWindowsOwned => [
        "Windows schützt diese Liste vor Änderungen",
        "Windows protects this list against changes"
    ],
    AutorunsWhyUnswitchable => [
        "Für diesen Eintrag hat Windows keinen Schalter",
        "Windows has no switch for this entry"
    ],
    AutorunsRiskyTitle => ["Autorun-Eintrag deaktivieren", "Disable autorun entry"],
    AutorunsRiskyConfirm => [
        "\"{}\" wirklich deaktivieren? Ab dem nächsten Start können Geräte, das Netzwerk oder die Anmeldung ausfallen. Der Eintrag lässt sich hier wieder aktivieren, solange Windows startet.",
        "Really disable \"{}\"? Devices, the network or the sign-in may fail from the next start on. You can enable it here again as long as Windows starts."
    ],
    DeleteCmd => ["Löschen", "Delete"],
    DeletedWord => ["Gelöscht", "Deleted"],
    AutorunsWhyCannotDelete => [
        "Dieser Eintrag kann hier nur deaktiviert, nicht gelöscht werden",
        "This entry can only be disabled here, not deleted"
    ],
    AutorunsDeleteTitle => ["Autorun-Eintrag löschen", "Delete autorun entry"],
    AutorunsDeleteConfirm => [
        "\"{}\" wirklich dauerhaft entfernen?\n\nSpeicherort: {}\n\nDie Autostart-Registrierung wird entfernt (die eigentliche Programmdatei bleibt erhalten). Dieser Vorgang lässt sich hier nicht rückgängig machen.",
        "Really permanently delete \"{}\"?\n\nLocation: {}\n\nThis removes the autostart registration (the executable file itself is kept). This action cannot be undone here."
    ],
    AutorunsDeleteRiskyConfirm => [
        "\"{}\" wirklich dauerhaft entfernen?\n\nSpeicherort: {}\n\nWarnung: Ab dem nächsten Start können Geräte, das Netzwerk oder die Anmeldung ausfallen. Dieser Vorgang lässt sich hier nicht rückgängig machen.",
        "Really permanently delete \"{}\"?\n\nLocation: {}\n\nWarning: devices, the network or the sign-in may fail from the next start on. This action cannot be undone here."
    ],
    JumpToEntry => ["Zum Eintrag springen…", "Jump to entry…"],
    JumpToEntryTip => [
        "Öffnet den Registrierungsschlüssel in Regedit (bzw. den Ordner oder die Aufgabenplanung)",
        "Opens the registry key in Regedit (or the folder / Task Scheduler)"
    ],
    AutorunsAllCategories => ["Alle Kategorien", "All categories"],
    AutorunsCategoryLogon => ["Anmeldung (Run-Keys, Autostart-Ordner)", "Logon (Run keys, Startup folders)"],
    AutorunsCategoryWinlogon => ["Winlogon", "Winlogon"],
    AutorunsCategoryIFEO => ["IFEO (Image File Execution Options)", "IFEO (Image File Execution Options)"],
    AutorunsCategoryAppInitDLLs => ["AppInit-DLLs", "AppInit DLLs"],
    AutorunsCategoryKnownDLLs => ["KnownDLLs", "KnownDLLs"],
    AutorunsCategoryLsa => ["LSA-Pakete", "LSA packages"],
    AutorunsCategoryNetworkProviders => ["Netzwerkanbieter", "Network providers"],
    AutorunsCategoryPrintMonitors => ["Druckmonitore und -anbieter", "Print monitors and providers"],
    AutorunsCategoryExplorer => ["Explorer-Erweiterungen", "Explorer extensions"],
    AutorunsCategoryScheduledTasks => ["Geplante Tasks", "Scheduled tasks"],
    AutorunsCategoryServices => ["Dienste", "Services"],
    AutorunsCategoryDrivers => ["Treiber", "Drivers"],
    AutorunsCategoryCodecs => ["Codecs", "Codecs"],
    AutorunsCategoryWinsock => ["Winsock-Anbieter (LSP)", "Winsock providers (LSP)"],
    AutorunsCategoryBootExecute => ["Programme beim Systemstart (BootExecute)", "Boot execute"],
    AutorunsCategoryWmi => ["WMI-Ereignisse", "WMI event consumers"],
    AutorunsCategoryOffice => ["Office-Add-ins", "Office add-ins"],
    ColCategory => ["Kategorie", "Category"],
    AutorunsDescIfeoDebugger => [
        "IFEO-Debugger-Hijack: Dieser Befehl wird anstelle des Programms ausgeführt",
        "IFEO Debugger hijack: this command runs instead of the image"
    ],
    AutorunsDescAppinitDisabled => [
        "LoadAppInit_DLLs=0: AppInit-DLLs sind derzeit deaktiviert",
        "LoadAppInit_DLLs=0: AppInit DLLs are currently disabled"
    ],
    AutorunsDescAppinitRequireSigned => [
        "RequireSignedAppInit_DLLs=1: nur signierte DLLs werden geladen",
        "RequireSignedAppInit_DLLs=1: only signed DLLs load"
    ],
    AutorunsDescPendingDelete => [
        "Zum Löschen beim nächsten Neustart vorgemerkt",
        "Scheduled for deletion at next reboot"
    ],
    AutorunsDescPendingRename => [
        "Zum Umbenennen beim nächsten Neustart vorgemerkt",
        "Scheduled for rename at next reboot"
    ],
    AutorunsDescPendingReplace => [
        "Zum Ersetzen beim nächsten Neustart vorgemerkt",
        "Scheduled for replacement at next reboot"
    ],
    LiveKernelDumpHeading => [
        "Speicherabbildoptionen für Livekernel",
        "Live kernel memory dump options"
    ],
    LiveKernelDumpHint => [
        "Gilt beim Erstellen eines Livekernel-Speicherabbilds für den System-Prozess (PID 4). Erfordert Administratorrechte.",
        "Applies when creating a live kernel memory dump on the System process (PID 4). Requires administrator privileges."
    ],
    LiveKernelAbortLowMem => [
        "Abbrechen, wenn nicht genügend Arbeitsspeicher verfügbar ist",
        "Abort if memory is insufficient"
    ],
    LiveKernelHypervisorPages => [
        "Hypervisorseiten erfassen",
        "Capture Hypervisor pages"
    ],
    LiveKernelNonEssentialPages => [
        "Nicht wesentliche Seiten einschließen",
        "Include non-essential pages"
    ],
    LiveKernelUserPages => [
        "Benutzerseiten erfassen",
        "Capture User pages"
    ],
    CreateLiveKernelDump => [
        "Livekernel-Speicherabbilddatei erstellen…",
        "Create live kernel memory dump file…"
    ],
    CreateLiveKernelDumpTip => [
        "Erstellt ein Livekernel-Speicherabbild des laufenden Windows-Kernels ohne Neustart (erfordert Administratorrechte).",
        "Creates a live memory dump of the running Windows kernel without rebooting (requires administrator privileges)."
    ],
    DumpLiveKernel => ["Livekernel", "Live kernel"],
    AutorunsDescKnownDllOutside => [
        "KnownDLL außerhalb von System32: {}",
        "KnownDLL outside System32: {}"
    ],
    AutorunsDescStart => ["Start: {}", "Start: {}"],
    AutorunsDescCoreKernel => ["Core-Kernel-Komponente", "Core kernel component"],
    AutorunsDescLoadedModule => ["Geladenes Kernel-Modul", "Loaded kernel module"],
    AutorunsDescAuthor => ["Autor: {}", "Author: {}"],
    AutorunsDescAdditionalActions => ["Zusätzliche Aktionen: {}", "Additional actions: {}"],
    // Short tab-strip labels (the full category names stay on the hover tooltip).
    AutorunsTabEverything => ["Alle", "Everything"],
    AutorunsTabLogon => ["Anmeldung", "Logon"],
    AutorunsTabExplorer => ["Explorer", "Explorer"],
    AutorunsTabTasks => ["Tasks", "Tasks"],
    AutorunsTabServices => ["Dienste", "Services"],
    AutorunsTabDrivers => ["Treiber", "Drivers"],
    AutorunsTabWinlogon => ["Winlogon", "Winlogon"],
    AutorunsTabIFEO => ["IFEO", "IFEO"],
    AutorunsTabAppInit => ["AppInit", "AppInit"],
    AutorunsTabKnownDLLs => ["KnownDLLs", "KnownDLLs"],
    AutorunsTabLsa => ["LSA", "LSA"],
    AutorunsTabNetwork => ["Netzwerk", "Network"],
    AutorunsTabPrint => ["Druck", "Print"],
    AutorunsTabCodecs => ["Codecs", "Codecs"],
    AutorunsTabWinsock => ["Winsock", "Winsock"],
    AutorunsTabBootExecute => ["Boot", "Boot"],
    AutorunsTabWmi => ["WMI", "WMI"],
    AutorunsTabOffice => ["Office", "Office"],
    AutorunsColEntry => ["Autorun-Eintrag", "Autorun entry"],
    AutorunsColImagePath => ["Abbildpfad", "Image path"],
    AutorunsColLocation => ["Speicherort", "Location"],
    AutorunsExport => ["Als CSV kopieren", "Copy as CSV"],
    AutorunsExported => [
        "{} Einträge als CSV in die Zwischenablage kopiert",
        "{} entries copied to the clipboard as CSV"
    ],
    AutorunsUnsignedOnly => ["Nur unsignierte", "Unsigned only"],
    AutorunsHideDisabled => ["Deaktivierte ausblenden", "Hide disabled"],
    AutorunsGrouped => ["Gruppiert", "Grouped"],
    AutorunsStatusCounts => ["{} Einträge · {} angezeigt", "{} entries · {} shown"],
    AutorunsDetails => ["Details", "Details"],
    AutorunsNoSelection => [
        "Eintrag auswählen, um Details zu sehen",
        "Select an entry to see its details"
    ],
    AutorunsPropPath => ["Abbildpfad:", "Image path:"],
    AutorunsPropDescription => ["Beschreibung:", "Description:"],

    // ------------------------------------------------ services tab
    ServicesUnavailable => ["Dienste nicht verfügbar: {}", "Services unavailable: {}"],
    ServiceDoneToast => ["ausgeführt", "action completed for"],
    ServiceStopRefused => [
        "\"{}\" unterstützt kein Anhalten und bleibt bis zum Neustart von Windows aktiv.",
        "\"{}\" does not support being stopped and stays active until Windows restarts."
    ],
    ServiceStopConfirm => [
        "Dienst \"{}\" wirklich anhalten? Abhängige Dienste und Funktionen können dadurch ausfallen.",
        "Really stop service \"{}\"? Dependent services and functionality may fail."
    ],
    ServiceRestartConfirm => [
        "Dienst \"{}\" wirklich neu starten?",
        "Really restart service \"{}\"?"
    ],
    ServiceRunning => ["Der Dienst wird ausgeführt", "The service is running"],
    ServiceNotRunning => ["Der Dienst wird nicht ausgeführt", "The service is not running"],
    ActionAlreadyRunning => [
        "Es läuft bereits eine Dienstaktion",
        "A service action is already running"
    ],
    ActionFailed => ["Aktion fehlgeschlagen", "Action failed"],

    // ------------------------------------------------ users tab
    SessionsUnavailable => ["Sitzungen nicht verfügbar: {}", "Sessions unavailable: {}"],
    SessionDisconnected => ["Sitzung getrennt", "Session disconnected"],
    UserSignedOut => ["Benutzer abgemeldet", "User signed out"],
    UserControlUnavailable => [
        "Sitzungsverwaltung auf dieser Plattform nicht verfügbar",
        "Session control is unavailable on this platform"
    ],
    SessionActionNeedsSession => [
        "Für diese Zeile ist keine Anmeldesitzung gelistet: nichts zu trennen, nichts abzumelden.",
        "No login session is listed for this row: there is nothing to disconnect or sign out."
    ],

    // ------------------------------------------------ app history
    HistorySinceLine => ["Ressourcenauslastung seit", "Resource usage since"],
    HistoryForAccounts => ["für aktuelle Benutzer- und Systemkonten.", "for the current user and system accounts."],
    ClearHistoryLink => ["Auslastungsverlauf löschen", "Delete usage history"],
    ClearHistoryConfirm => [
        "Auslastungsverlauf wirklich löschen? Die gespeicherte CPU-Zeit und der Netzwerkverkehr werden zurückgesetzt.",
        "Really delete usage history? The stored CPU time and network traffic are reset."
    ],
    HistoryCleared => ["Auslastungsverlauf gelöscht", "Usage history deleted"],
    HistoryLocalNote => [
        "Lokaler Verlauf, der nur während der Ausführung von Taskman erfasst wird; der Windows-SRUM-Verlauf wird nicht importiert.",
        "Local history collected only while Taskman is running; Windows SRUM history is not imported."
    ],

    // ------------------------------------------------ performance tab
    // Graph captions take the CONFIGURED window ("30 Sekunden", "2 min"), not
    // a hardcoded minute: the window is a setting, and the old strings claimed
    // 60 seconds whatever it was set to. The unit belongs to the scale label on
    // the right, which states the real one.
    UtilizationWindow => ["Auslastung, {} (%)", "Utilization, {} (%)"],
    MemUsageWindow => ["Speicherauslastung, {}", "Memory usage, {}"],
    CommittedWindow => ["Zugesicherter Speicher, {}", "Committed memory, {}"],
    TransferRateWindow => ["Übertragungsrate, {}", "Transfer rate, {}"],
    ActiveTimeWindow => ["Aktive Zeit, {}", "Active time, {}"],
    Receive60s => ["Empfangen in 60 Sekunden (KBit/s)", "Receive for 60 seconds (Mbps)"],
    Send60s => ["Senden in 60 Sekunden (KBit/s)", "Send for 60 seconds (Mbps)"],
    GpuMemWindow => ["GPU-Speicher, {}", "GPU memory, {}"],
    GpuDedicatedWindow => ["Dedizierter GPU-Speicher, {}", "Dedicated GPU memory, {}"],
    GpuSharedWindow => ["Gemeinsamer GPU-Speicher, {}", "Shared GPU memory, {}"],
    StatUtilization => ["Auslastung", "Utilization"],
    StatSpeed => ["Geschwindigkeit", "Speed"],
    StatProcesses => ["Prozesse", "Processes"],
    StatThreads => ["Threads", "Threads"],
    StatHandles => ["Handles", "Handles"],
    StatUptime => ["Betriebszeit", "Up time"],
    KvBaseSpeed => ["Basisgeschwindigkeit:", "Base speed:"],
    KvSockets => ["Sockets:", "Sockets:"],
    KvCores => ["Kerne:", "Cores:"],
    KvLogical => ["Logische Prozessoren:", "Logical processors:"],
    KvVirtualization => ["Virtualisierung:", "Virtualization:"],
    KvL1Cache => ["L1-Cache:", "L1 cache:"],
    KvL2Cache => ["L2-Cache:", "L2 cache:"],
    KvL3Cache => ["L3-Cache:", "L3 cache:"],
    VirtEnabled => ["Aktiviert", "Enabled"],
    VirtDisabled => ["Deaktiviert", "Disabled"],
    MemTitle => ["Arbeitsspeicher", "Memory"],
    StatInUse => ["In Verwendung", "In use"],
    StatCommitted => ["Zugesichert", "Committed"],
    MemModified => ["Geändert", "Modified"],
    MemStandby => ["Bereitschaft", "Standby"],
    MemFree => ["Frei", "Free"],
    StatCached => ["Zwischengespeichert", "Cached"],
    StatPagedPool => ["Ausgelagerter Pool", "Paged pool"],
    StatNonPagedPool => ["Nicht ausgelagerter Pool", "Non-paged pool"],
    KvTotal => ["Gesamt:", "Total:"],
    KvAvailable => ["Verfügbar:", "Available:"],
    KvCommitLimit => ["Commit-Limit:", "Commit limit:"],
    KvSsid => ["SSID:", "SSID:"],
    KvPagefile => ["Auslagerungsdatei:", "Page file:"],
    KvSwap => ["Auslagerungsspeicher:", "Swap:"],
    PageFilesHeading => ["Auslagerungsdateien", "Page files"],
    PageFilePeak => ["Spitzenwert: {}", "Peak: {}"],
    NoPageFiles => ["Keine", "None"],
    KvRamSpeed => ["Geschwindigkeit:", "Speed:"],
    KvSlotsUsed => ["Belegte Steckplätze:", "Slots used:"],
    KvFormFactor => ["Bauform:", "Form factor:"],
    KvHwReserved => ["Für Hardware reserviert:", "Hardware reserved:"],
    KvAdapter => ["Adapter:", "Adapter:"],
    DiskTitle => ["Datenträger", "Disk"],
    StatActiveTime => ["Aktive Zeit", "Active time"],
    StatRead => ["Lesen", "Read"],
    StatWrite => ["Schreiben", "Write"],
    KvAvgResponse => ["Durchschnittl. Reaktionszeit:", "Average response time:"],
    KvCapacity => ["Kapazität:", "Capacity:"],
    KvVolumes => ["Volumes:", "Volumes:"],
    KvDiskType => ["Typ:", "Type:"],
    KvUsedSpace => ["Belegt:", "Used space:"],
    KvFreeSpace => ["Frei:", "Free space:"],
    StatReceive => ["Empfangen", "Receive"],
    StatSend => ["Senden", "Send"],
    KvTotalReceived => ["Insgesamt empfangen:", "Total received:"],
    KvTotalSent => ["Insgesamt gesendet:", "Total sent:"],
    KvLinkSpeed => ["Verbindungsgeschwindigkeit:", "Connection speed:"],
    KvIpv4 => ["IPv4-Adresse:", "IPv4 address:"],
    KvIpv6 => ["IPv6-Adresse:", "IPv6 address:"],
    KvSignal => ["Signalstärke:", "Signal strength:"],
    WifiDetailsToggle => [
        "WLAN-Details anzeigen (SSID, Signalstärke)",
        "Show Wi-Fi details (SSID, signal strength)"
    ],
    WifiDetailsHint => [
        "Windows wertet SSID und Signalstärke als Standortdaten. Beim ersten Anzeigen der Netzwerkkarte kann eine einmalige Standortfreigabe angefragt werden; abgefragt wird nur, solange diese Karte sichtbar ist.",
        "Windows treats SSID and signal strength as location data. The first time the network card is shown a one-time location permission prompt may appear; TRusty Task Man queries only while that card is visible."
    ],
    FileIoTrackingLabel => ["Datei-I/O-Erfassung:", "Per-file I/O tracking:"],
    FileIoTrackingOnDemand => ["Bei Bedarf", "On demand"],
    FileIoTrackingWhileRunning => ["Solange TRusty Task Man läuft", "While TRusty Task Man runs"],
    FileIoTrackingAlways => ["Immer (Kerndienst)", "Always (core service)"],
    FileIoTrackingHintOnDemand => [
        "Erfasst Datei-I/O erst beim Öffnen von Prozesseigenschaften → I/O und beendet die Verfolgung 60 s nach dem Schließen. Keine Hintergrund-Kernelverfolgung im Leerlauf oder beim Spielen.",
        "Traces per-file I/O only while Process Properties → I/O is open and stops 60 s after closing. Zero background kernel tracing while idle or gaming."
    ],
    FileIoTrackingHintWhileRunning => [
        "Hält die Datei-I/O-Verfolgung aktiv, solange TRusty Task Man läuft (auch im Infobereich), und beendet sie sofort beim Beenden von TRusty Task Man. Verwendet unter Windows ausschließlich private ETW-Sitzungen.",
        "Keeps per-file I/O tracing active while TRusty Task Man is running (including in the tray) and stops it immediately when TRusty Task Man exits. Uses private ETW sessions only on Windows."
    ],
    FileIoTrackingHintAlways => [
        "Hält die Datei-I/O-Verfolgung des Kerndienstes ab Systemstart aktiv, sodass auch bei einem Kaltstart von TRusty Task Man frühere Dateizugriffe sichtbar sind. Benötigt den installierten Kerndienst.",
        "Keeps the core service's per-file I/O trace active from boot so earlier file activity is already recorded on a cold launch. Requires the installed core service."
    ],
    WifiDeniedHint => [
        "WLAN-Details gesperrt: Windows verlangt eine Standortfreigabe.",
        "Wi-Fi details blocked: Windows requires location permission."
    ],
    OpenLocationSettings => [
        "Standorteinstellungen öffnen",
        "Open Location settings"
    ],
    ThroughputWindow => ["Durchsatz, {}", "Throughput, {}"],
    CardSentRecv => ["Ges.: {}  Empf.: {}", "S: {}  R: {}"],

    // ------------------------------------------------ graph hover readout
    GraphNow => ["jetzt", "now"],
    GraphAgoSeconds => ["vor {} s", "{} s ago"],
    GraphAgoMinutes => ["vor {} min", "{} min ago"],
    ShowKernelTimesShort => ["Kernelzeit", "Kernel time"],
    SeriesTotal => ["Gesamt", "Total"],
    GpuTitle => ["GPU", "GPU"],
    GpuMemStat => ["GPU-Speicher", "GPU memory"],
    GpuDedicatedStat => ["Dedizierter Speicher", "Dedicated memory"],
    GpuSharedStat => ["Gemeinsamer Speicher", "Shared memory"],
    StatTemperature => ["Temperatur", "Temperature"],
    KvDedicatedCapacity => [
        "Dedizierter Speicher (Kapazität):",
        "Dedicated memory (capacity):"
    ],
    KvDedicatedMem => ["Dedizierter Speicher:", "Dedicated memory:"],
    KvTemperature => ["Temperatur:", "Temperature:"],
    KvDriverVersion => ["Treiberversion:", "Driver version:"],
    KvDriverDate => ["Treiberdatum:", "Driver date:"],
    KvDirectXVersion => ["DirectX-Version:", "DirectX version:"],
    KvPhysicalLocation => ["Physischer Standort:", "Physical location:"],
    PciLocationFmt => [
        "PCI-Bus {}, Gerät {}, Funktion {}",
        "PCI bus {}, device {}, function {}"
    ],
    KvEnginePrefix => ["Engine", "Engine"],

    // ------------------------------------------------ toasts
    ProcessEndedToast => ["Prozess {} beendet", "Process {} ended"],
    NameEndedToast => ["{} beendet", "{} ended"],
    TreeOfEndedToast => ["Struktur von {} beendet", "Tree of {} ended"],
    StartedMsg => ["Gestartet: {}", "Started: {}"],
    ErrMsg => ["Fehler: {}", "Error: {}"],
    DumpWrittenMsg => ["Speicherabbild gespeichert: {}", "Dump written: {}"],
    DumpAlreadyRunning => ["Ein Speicherabbild wird bereits erstellt", "A dump is already being created"],
    NoServiceForPid => ["Kein Dienst mit PID {} gefunden", "No service with PID {} found"],
    NoFileForProcess => ["Kein Dateipfad verfügbar", "No file path available"],
    ProcessExited => ["(Prozess wurde beendet)", "(process has exited)"],
    // Pseudo-rows for CPU time no live process can be charged with
    // (interrupt/DPC servicing; programs that terminated during the
    // sampling window — compiler churn, scripts, installers).
    SystemInterrupts => ["Systeminterrupts", "System interrupts"],
    TerminatedProcesses => ["Beendete Prozesse ({})", "Terminated processes ({})"],
    TerminatedProcessesPlain => ["Beendete Prozesse", "Terminated processes"],
    TerminatedTooltip => ["CPU von Prozessen, die sich seit der letzten Aktualisierung beendet haben: {}", "CPU of processes that exited since the last refresh: {}"],
    PropPath => ["Pfad:", "Path:"],
    PrioritySetMsg => ["Priorität: {}", "Priority: {}"],
    CoreTypeSetMsg => ["Kerntyp: {}", "Core type: {}"],
    ProcessEnded => ["beendet", "ended"],
    TreeEndedFor => ["Struktur von", "Tree of"],
    TreeEnded => ["Struktur beendet", "Tree ended"],
    DumpWritten => ["Speicherabbild gespeichert:", "Dump written:"],
    DumpFailed => ["Speicherabbild fehlgeschlagen", "Failed to create dump"],
    DumpCancelled => ["Erstellung des Speicherabbilds abgebrochen", "Dump creation canceled"],
    DumpCancelling => ["Wird abgebrochen...", "Canceling..."],
    DumpCreating => ["Speicherabbild wird erstellt...", "Creating dump file..."],
    DumpElapsed => ["Verstrichene Zeit:", "Elapsed:"],
    SelectDumpFolder => [
        "Zielordner für Speicherabbilder auswählen",
        "Select folder for dump files"
    ],
    DumpBatchWrittenMsg => [
        "{} Speicherabbilder gespeichert in {}",
        "{} dump files written to {}"
    ],
    DumpBatchPartialMsg => [
        "{} von {} Speicherabbildern gespeichert; {} Fehler",
        "{} of {} dump files written; {} failed"
    ],
    DumpBatchProgress => [
        "Speicherabbild {} von {} wird erstellt...",
        "Creating dump file {} of {}..."
    ],
    ErrorPrefix => ["Fehler:", "Error:"],
    PrioritySet => ["Priorität:", "Priority:"],
    AffinitySet => ["Affinität gesetzt", "Affinity updated"],
    SavedProcessRuleFailed => [
        "Gespeicherte Prozessregel für PID {} konnte nicht angewendet werden: {}",
        "Could not apply saved process rule for PID {}: {}"
    ],
    ActionQueueFull => [
        "Zu viele Systemaktionen warten; bitte erneut versuchen",
        "Too many system actions are queued; please try again"
    ],
    EfficiencyChanged => ["Effizienzmodus geändert", "Efficiency mode changed"],

    // ------------------------------------------------ column tooltips
    TipProcessesMemory => [
        "Arbeitsspeicher (aktiver privater Arbeitssatz). Weitere Speichermetriken (Arbeitssatz, Spitzenwert, gemeinsam, zugesichert) können im Reiter Details hinzugefügt werden.",
        "Memory (active private working set). Additional memory metrics (working set, peak, shared, commit) can be added in Details.",
    ],
    TipProcessesMemoryRss => [
        "Arbeitsspeicher (Resident Set Size, RSS). Weitere Speichermetriken (Spitzenwert, zugesicherter Speicher) können im Reiter Details hinzugefügt werden.",
        "Memory (resident set size, RSS). Additional memory metrics (peak, commit size) can be added in Details.",
    ],
    TipMemoryWsPrivate => [
        "Arbeitsspeicher (aktiver privater Arbeitssatz): Vom Prozess exklusiv belegter physischer Speicher.",
        "Memory (active private working set): physical memory exclusively used by this process.",
    ],
    TipMemoryRss => [
        "Arbeitsspeicher (Resident Set Size, RSS): Derzeit vom Prozess belegter physischer Speicher (privat + gemeinsam).",
        "Memory (resident set size, RSS): physical memory currently used by this process (private + shared).",
    ],
    TipWorkingSet => [
        "Arbeitssatz (Speicher): Derzeit genutzter physischer Gesamtspeicher des Prozesses (privat + gemeinsam).",
        "Working set (memory): total physical memory currently in use by the process (private + shared).",
    ],
    TipPeakWorkingSet => [
        "Maximaler Arbeitssatz (Speicher): Maximale Menge an physischem Speicher seit Prozessstart.",
        "Peak working set (memory): maximum physical memory used by the process since startup.",
    ],
    TipSharedWorkingSet => [
        "Gemeinsamer Arbeitssatz: Physischer Speicher, der mit anderen Prozessen geteilt wird.",
        "Memory (shared working set): physical memory in use by the process that is shared with others.",
    ],
    TipCommitSize => [
        "Zugesicherter Speicher: Vom Betriebssystem für den Prozess reservierter virtueller Speicher.",
        "Commit size: virtual memory reserved by the operating system for the process.",
    ],
    // Linux measures some of the same cells differently; these notes are
    // attached only there, so Windows never reads a disclaimer for a
    // measurement it actually takes.
    TipNetLinuxTcpOnly => [
        "Netzwerk pro Prozess zählt auf Linux nur TCP: UDP, QUIC und anderer Datagramm-Verkehr lassen sich ohne Ablaufverfolgung keinem Prozess zuordnen.",
        "Per-process network counts TCP only on Linux: UDP, QUIC and other datagram traffic cannot be attributed to a process without tracing.",
    ],
    TipDiskActiveLinuxEstimate => [
        "Auf Linux geschätzt: der Anteil des Prozesses an den Block-Bytes der Datenträger, verteilt auf deren gemessene aktive Zeit - keine gemessene Bedienzeit dieses Prozesses.",
        "An estimate on Linux: the process's share of the disks' block-layer bytes spread over their measured active time - not this process's measured service time.",
    ],
    TipHandlesLinuxFds => [
        "Auf Linux sind das die offenen Dateideskriptoren des Prozesses - eine andere Objektklasse als die Kernel-Handles von Windows.",
        "On Linux this is the process's open file descriptors - a different object class than Windows kernel handles.",
    ],
    TipMemoryLinuxFallback => [
        "Privater Arbeitssatz; wo smaps_rollup nicht lesbar ist, stattdessen der gesamte residente Speicher (RSS) des Prozesses.",
        "Private working set; where smaps_rollup cannot be read, the process's total resident memory (RSS) instead.",
    ],
    TipMemoryRssFallback => [
        "Ohne lesbares smaps_rollup zeigt diese Zelle den gesamten residenten Speicher (RSS) statt des privaten Arbeitssatzes.",
        "Without a readable smaps_rollup this cell shows total resident memory (RSS) instead of the private working set.",
    ],

    // ------------------------------------------------ misc words
    Bit32 => ["32 Bit", "32-bit"],
    Bit64 => ["64 Bit", "64-bit"],

    // ------------------------------------------------ keyboard help (F1)
    // Key names follow the labels printed on German/English keyboards so a
    // shortcut reads the way the user would say it out loud.
    HelpTitle => ["Tastaturkürzel", "Keyboard shortcuts"],
    KeyCtrl => ["Strg", "Ctrl"],
    KeyShift => ["Umschalt", "Shift"],
    KeyAlt => ["Alt", "Alt"],
    KeyMenuKey => ["Menütaste", "Menu key"],
    KeyDel => ["Entf", "Del"],
    KeyTabKey => ["Tabulator", "Tab"],
    KeyEsc => ["Esc", "Esc"],
    KeyEnter => ["Eingabetaste", "Enter"],
    KeySpace => ["Leertaste", "Space"],
    KeyArrows => ["Pfeiltasten", "Arrow keys"],
    HelpRefresh => ["Daten aktualisieren", "Refresh data"],
    HelpSearch => ["Prozesssuche fokussieren", "Focus the process search"],
    HelpNextPage => ["Nächste Seite", "Next page"],
    HelpPrevPage => ["Vorige Seite", "Previous page"],
    HelpJumpPage => ["Direkt zu Seite 1–9 springen", "Jump directly to page 1–9"],
    HelpEndTask => [
        "Markierte Prozesse beenden (mit Bestätigung)",
        "End selected processes (with confirmation)",
    ],
    HelpContextMenu => [
        "Kontextmenü der Auswahl öffnen",
        "Open the context menu of the selection",
    ],
    HelpMoveSelection => ["Tabellenauswahl bewegen", "Move the table selection"],
    HelpRowAction => [
        "Zeilenaktion ausführen / Suche übernehmen",
        "Run the row action / commit the search",
    ],
    HelpToggleSelect => [
        "Zeile in die Auswahl aufnehmen oder entfernen",
        "Add or remove the row from the selection",
    ],
    HelpExtendSelection => [
        "Markierung bis zur Zeile erweitern",
        "Extend the selection to the row",
    ],
    HelpSelectAll => ["Alle Prozesse auswählen", "Select all processes"],
    HelpPageSelection => [
        "Auswahl seitenweise bewegen",
        "Move the selection by a page",
    ],
    KeyPageKeys => ["Bild auf / Bild ab", "PgUp / PgDn"],
    HelpResizeColumn => [
        "Fokussierte Spalte um 8 px ändern (Umschalt: 32 px)",
        "Resize the focused column by 8 px (Shift: 32 px)",
    ],
    HelpFitColumn => [
        "Fokussierte Spalte an den Inhalt anpassen",
        "Size the focused column to fit",
    ],
    HelpFocusRegions => ["Zwischen Suchfeld, Seitenleiste, Befehlen, Inhalt und Meldungen wechseln", "Move between search, sidebar, commands, content, and notifications"],
    HelpHeaderColumns => ["Spalte wählen; Eingabetaste sortiert", "Choose a column; Enter sorts"],
    HelpReorderColumn => ["Verschiebbare Spalte umordnen", "Reorder a movable column"],
    HelpChartScrub => ["Diagrammwerte nach Zeit durchgehen", "Explore chart samples over time"],
    HelpPerfSplitter => ["Breite der Leistungskarten ändern", "Resize the Performance card column"],
    PerfCardsWidth => ["Breite der Leistungskarten", "Performance card width"],
    HelpTabGeneral => [
        "Zwischen Steuerelementen wechseln",
        "Move between controls",
    ],
    HelpEscGeneral => [
        "Dialog schließen / Suche löschen",
        "Close a dialog / clear the search",
    ],
    HelpToggleHelp => ["Diese Hilfe ein- oder ausblenden", "Show or hide this help"],

    // ------------------------------------------------ about (settings)
    AboutHeading => ["Über", "About"],
    AboutVersion => ["Version {}", "Version {}"],
    AboutLicense => ["MIT-Lizenz", "MIT License"],
    AboutShowLicense => ["Lizenztext", "License text"],
    AboutComponents => [
        "Enthält angepasste Versionen von egui (MIT oder Apache 2.0) und winit (Apache 2.0).",
        "Contains modified versions of egui (MIT or Apache 2.0) and winit (Apache 2.0)."
    ],

    // ------------------------------------------------ window title
    WindowTitle => [crate::APP_NAME, crate::APP_NAME],

    // ------------------------------------------------ taskbar monitor
    TaskbarMonitorHeading => ["Taskleisten-Monitor", "Taskbar monitor"],
    TaskbarMonitorEnable => [
        "Auslastung in der Taskleiste anzeigen",
        "Show performance in taskbar",
    ],
    TaskbarMonitorHint => [
        "Zeigt CPU, RAM, Netzwerk und optional freien Speicherplatz neben dem Infobereich. Solange aktiv, bleibt TRusty Task Man beim Schließen im Infobereich.",
        "Displays CPU, RAM, network, and optional free disk space next to the system tray. While active, closing the window keeps TRusty Task Man in the tray.",
    ],
    TaskbarMetricsLabel => ["Angezeigte Werte:", "Displayed metrics:"],
    TaskbarMetricCpu => ["CPU", "CPU"],
    TaskbarMetricRam => ["RAM", "RAM"],
    TaskbarMetricNetwork => ["Netzwerk", "Network"],
    TaskbarMetricDisk => ["Freier Speicherplatz", "Free disk space"],
    TaskbarDiskVolumeLabel => ["Laufwerk:", "Drive:"],
    TaskbarDiskVolumeAuto => ["Systemlaufwerk (automatisch)", "System drive (automatic)"],
    TaskbarDiskVolumesSelected => ["{} Laufwerke ausgewählt", "{} drives selected"],
    TaskbarDiskTooltipFreeOf => ["{} frei von {}", "{} free of {}"],
    TaskbarDiskTooltipUsed => ["{}% belegt", "{}% used"],
    TaskbarDiskTooltipUnavailable => ["Nicht verfügbar", "Unavailable"],
    TaskbarFontFamilyLabel => ["Schriftart:", "Font:"],
    TaskbarFontSizeLabel => ["Schriftgröße:", "Font size:"],
    TaskbarNetUnitLabel => ["Netzwerkeinheit:", "Network unit:"],
    TaskbarUnitAuto => ["Automatisch", "Auto"],
    TaskbarNetUnitBits => [
        "Netzwerkrate in Bit/s statt Byte/s",
        "Show network speed in bits/s instead of Bytes/s",
    ],
    TaskbarColorLabel => ["Textfarbe:", "Text color:"],
    TaskbarColorAuto => ["Automatisch (Taskleiste)", "Auto (taskbar theme)"],
    TaskbarColorCustom => ["Benutzerdefiniert", "Custom"],

    // ------------------------------------------------ kernel drivers
    TabDrivers => ["Treiber", "Drivers"],
    FilterAll => ["Alle", "All"],
    FilterMicrosoft => ["Microsoft", "Microsoft"],
    FilterSigned => ["Signiert", "Signed"],
    FilterUnsigned => ["Unsigniert", "Unsigned"],
    DriversAntiCheatHint => [
        "Hinweis: Die Abfrage von Kernel-Treibern kann bei manchen Spielen Anti-Cheat-Schutz (z. B. EAC, BattlEye) auslösen.",
        "Note: Enumerating kernel drivers may trigger anti-cheat protection in some games (e.g. EAC, BattlEye)."
    ],
    DriversBaseAddressesUnavailable => [
        "Basisadressen nicht verfügbar: Dieses Fenster läuft ohne erhöhte Rechte, und der Dienst von TRusty Task Man kann die Abfrage nicht beantworten.",
        "Base addresses unavailable: this window is not elevated and the TRusty Task Man service cannot answer."
    ],
    DriversBaseNotMapped => [
        "Nicht im Kernel geladen — ein nicht geladener Treiber hat keine Basisadresse.",
        "Not loaded in the kernel — a driver that is not loaded has no base address."
    ],
    DriversBaseUnavailable => [
        "Basisadresse nicht verfügbar (nicht abgefragt).",
        "Base address unavailable (not disclosed)."
    ],
    DriverNotStoppable => [
        "Dieser Treiber lässt sich nicht anhalten.",
        "This driver cannot be stopped."
    ],
    ColSignature => ["Signatur", "Signature"],
    ColDriverPath => ["Pfad", "Path"],
    DriversSummary => [
        "Treiber: {} | Microsoft: {} | Drittanbieter: {} | Unsigniert: {}",
        "Drivers: {} | Microsoft: {} | 3rd-party: {} | Unsigned: {}",
    ],
    SigMicrosoft => ["Microsoft", "Microsoft"],
    SigSigned => ["Signiert", "Signed"],
    SigUnsigned => ["Unsigniert", "Unsigned"],
    SigUnknown => ["Unbekannt", "Unknown"],
    SigPending => ["Wird geprüft…", "Checking…"],
    SmartHeading => ["S.M.A.R.T.", "S.M.A.R.T."],
    KvSmartHealth => ["Zustand:", "Health status:"],
    SmartHealthGood => ["Gut ({} %)", "Good ({} %)"],
    SmartHealthWarning => ["Warnung ({} %)", "Warning ({} %)"],
    KvPowerOnHours => ["Betriebsstunden:", "Power-on hours:"],
    KvTotalHostWrites => ["Geschrieben gesamt:", "Total host writes:"],
    KvTotalHostReads => ["Gelesen gesamt:", "Total host reads:"],
    KvFirmware => ["Firmware:", "Firmware:"],
    KvSerialNumber => ["Seriennummer:", "Serial number:"],
    KvInterface => ["Schnittstelle:", "Interface:"],
    KvStandard => ["Standard:", "Standard:"],
    KvPowerCycles => ["Einschaltvorgänge:", "Power cycles:"],
    KvAvailableSpare => ["Verfügbare Reserve:", "Available spare:"],
    SmartSpareThreshold => ["{} % (Schwelle {} %)", "{} % (threshold {} %)"],
    KvUnsafeShutdowns => ["Unsichere Abschaltungen:", "Unsafe shutdowns:"],
    KvMediaErrors => ["Medienfehler:", "Media errors:"],
    KvErrorLogEntries => ["Fehlerprotokolleinträge:", "Error log entries:"],
    SmartShowDetails => ["Alle S.M.A.R.T.-Details anzeigen", "Show all S.M.A.R.T. details"],
    SmartHideDetails => ["S.M.A.R.T.-Details ausblenden", "Hide S.M.A.R.T. details"],
    SmartColId => ["ID", "ID"],
    SmartColAttribute => ["Attribut", "Attribute"],
    SmartColRawHex => ["Rohwert (Hex)", "Raw (Hex)"],
    SmartColDecimal => ["Dezimal", "Decimal"],
}

/// Unit words that follow the UI language (used by the formatters).
pub fn unit_mbit_per_s() -> &'static str {
    match lang() {
        Lang::De => "MBit/s",
        Lang::En => "Mbps",
    }
}

/// Gigabit link speeds ("2,5 GBit/s" / "2.5 Gbps").
pub fn unit_gbit_per_s() -> &'static str {
    match lang() {
        Lang::De => "GBit/s",
        Lang::En => "Gbps",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three "unavailable" banners carry the platform's own reason as
    /// their only detail, and `trf` drops an argument a key has no `{}` for.
    ///
    /// Regression: these keys ended in a bare colon, so the Services, Startup
    /// and Users pages said something was unavailable and threw away the very
    /// error they had formatted.
    #[test]
    fn unavailable_banners_keep_the_platform_reason() {
        for key in [
            K::ServicesUnavailable,
            K::StartupUnavailable,
            K::SessionsUnavailable,
        ] {
            let rendered = trf(key, &["the platform reason"]);
            assert!(
                rendered.contains("the platform reason"),
                "{key:?} dropped the reason it was handed: {rendered:?}"
            );
            assert!(
                !rendered.contains("{}"),
                "{key:?} left a placeholder behind: {rendered:?}"
            );
        }
    }

    #[test]
    fn an_argument_is_never_read_as_a_placeholder() {
        assert_eq!(fill("{} by {}", &["a {} b", "c"]), "a {} b by c");
        assert_eq!(fill("{}{}", &["x"]), "x{}");
        assert_eq!(fill("none", &["x"]), "none");
    }

    /// Every key must carry BOTH languages, and `trf` substitutes `{}`
    /// positionally — so a German/English placeholder-count mismatch would
    /// leave a literal `{}` (or a lost argument) in one language only.
    #[test]
    fn every_key_has_both_translations_with_matching_placeholders() {
        for &key in ALL_KEYS {
            let (de, en) = lookup(key);
            assert!(!de.is_empty(), "{key:?} has an empty German string");
            assert!(!en.is_empty(), "{key:?} has an empty English string");
            assert_eq!(
                de.matches("{}").count(),
                en.matches("{}").count(),
                "{key:?} placeholder count differs between de/en: {de:?} vs {en:?}"
            );
            // `trf` knows `{}` alone. Regression: `{:#x}` reached the screen as
            // it is, and its argument landed in the next placeholder.
            for text in [de, en] {
                assert!(!text.contains("{:"), "{key:?} has a format spec: {text:?}");
            }
        }
    }

    /// The hover texts that explain an unknown counter are the only place the
    /// UI says WHY a cell reads "—", so they must exist in both languages and
    /// name the dash the cell actually shows.
    #[test]
    fn io_unavailable_hover_texts_are_translated_and_name_the_dash() {
        for key in [K::PropIoOtherUnavailable, K::PropIoLastIoTooltip] {
            let de = tr_in(Lang::De, key);
            let en = tr_in(Lang::En, key);
            assert!(!de.trim().is_empty(), "{key:?} has no German text");
            assert!(!en.trim().is_empty(), "{key:?} has no English text");
            assert_ne!(de, en, "{key:?} was not translated: both say {de:?}");
            assert!(
                de.contains('\u{2014}') && en.contains('\u{2014}'),
                "{key:?} does not name the dash the cell shows: {de:?} / {en:?}"
            );
        }
    }
}
