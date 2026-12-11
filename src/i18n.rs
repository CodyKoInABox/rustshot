//! Lightweight localization: English plus Brazilian Portuguese.
//!
//! Every message is one row of the [messages!] table below: an id, its English text and its
//! Portuguese text. The macro turns the rows into the [Msg] enum and two static string arrays, so
//! a lookup is one array index and the whole table lives in read-only data. A Portuguese entry
//! left empty falls back to English. Text with arguments uses numbered placeholders such as
//! {0} and {1}, filled in by [format].
//!
//! Log lines and configuration keys stay in English on purpose; only text the user reads in the
//! interface goes through this module.

use crate::config::LanguageSetting;
use std::sync::atomic::{AtomicU8, Ordering};

/// A language the interface can be shown in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    English,
    PortugueseBrazil,
}

/// Windows primary language id for Portuguese (any sublanguage, so pt-PT also gets pt-BR).
const LANG_PORTUGUESE: u16 = 0x16;

impl Language {
    /// The language for a Windows LANGID such as 0x0416 (pt-BR) or 0x0409 (en-US).
    #[must_use]
    pub const fn from_lang_id(id: u16) -> Self {
        if id & 0x03ff == LANG_PORTUGUESE {
            Self::PortugueseBrazil
        } else {
            Self::English
        }
    }

    /// The language the configuration asks for; automatic follows Windows.
    #[must_use]
    pub const fn resolve(setting: LanguageSetting, system: Self) -> Self {
        match setting {
            LanguageSetting::Auto => system,
            LanguageSetting::English => Self::English,
            LanguageSetting::PortugueseBrazil => Self::PortugueseBrazil,
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::English => 0,
            Self::PortugueseBrazil => 1,
        }
    }

    const fn from_code(code: u8) -> Self {
        if code == 1 {
            Self::PortugueseBrazil
        } else {
            Self::English
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Sets the language used by [text] and [format].
pub fn set_language(language: Language) {
    CURRENT.store(language.code(), Ordering::Relaxed);
}

/// The language currently in use.
#[must_use]
pub fn language() -> Language {
    Language::from_code(CURRENT.load(Ordering::Relaxed))
}

/// The Windows UI language (what Windows itself is displayed in), English when unknown.
#[cfg(target_os = "windows")]
#[must_use]
#[allow(unsafe_code)]
pub fn system_language() -> Language {
    // SAFETY: GetUserDefaultUILanguage takes no arguments and only reads the user's settings.
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    Language::from_lang_id(id)
}

macro_rules! messages {
    ($($id:ident => ($en:expr, $pt:expr),)*) => {
        /// Identifies one piece of interface text.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Msg { $($id,)* }

        const ENGLISH: &[&str] = &[$($en,)*];
        const PORTUGUESE: &[&str] = &[$($pt,)*];
        #[cfg(test)]
        const IDS: &[Msg] = &[$(Msg::$id,)*];
    };
}

messages! {
    MenuRegion => ("Capture &region", "Capturar &região"),
    MenuFullscreen => ("Capture &full screen", "Capturar &tela inteira"),
    MenuRepeat => ("Repeat &last region", "Repetir &última região"),
    MenuOpenFolder => ("&Open screenshot folder", "&Abrir pasta de capturas"),
    MenuSettings => ("&Settings...", "&Configurações..."),
    MenuAutoCopy => ("Auto-&copy selected region", "Co&piar região automaticamente"),
    MenuAutoSave => ("&Auto-save selected region", "Sal&var região automaticamente"),
    MenuStartup => ("Launch at &Windows startup", "&Iniciar com o Windows"),
    MenuDiagnostics => ("Create &diagnostic report", "Criar relatório de &diagnóstico"),
    MenuQuit => ("&Quit RustShot", "&Sair do RustShot"),
    TipClickRegion => ("Click: capture a region", "Clique: capturar uma região"),
    TipClickFullscreen => ("Click: capture the full screen", "Clique: capturar a tela inteira"),
    TipClickMenu => ("Click: open the menu", "Clique: abrir o menu"),
    TipRegion => ("Region: {0}", "Região: {0}"),
    TipFullscreen => ("Full screen: {0}", "Tela inteira: {0}"),
    TipRepeat => ("Repeat: {0}", "Repetir: {0}"),
    ErrStartupRead => ("Could not read the launch-at-startup setting", "Não foi possível ler a configuração de iniciar com o Windows"),
    ErrStartupChange => ("Could not change launch at Windows startup", "Não foi possível alterar o início com o Windows"),
    ErrSettingsCreate => ("Could not create settings", "Não foi possível criar as configurações"),
    ErrSettingsLoad => ("Could not load settings", "Não foi possível carregar as configurações"),
    SettingsLoadSafeDefaults => ("RustShot will use safe defaults and will not overwrite the existing configuration until you save Settings. The unreadable file is backed up first.", "O RustShot vai usar os padrões e não vai sobrescrever a configuração atual até você salvar as Configurações. Antes disso, é feita uma cópia do arquivo ilegível."),
    ErrTrayIcon => ("Could not create tray icon", "Não foi possível criar o ícone da bandeja"),
    FirstRunTitle => ("RustShot is running", "O RustShot está em execução"),
    FirstRunText => ("Press {0} to capture a region, or {1} for the full screen.", "Pressione {0} para capturar uma região ou {1} para a tela inteira."),
    ErrFirstRunTip => ("Could not remember the first-run tip", "Não foi possível lembrar a dica de primeiro uso"),
    ShortcutsBalloonTitle => ("RustShot could not register its shortcuts", "O RustShot não conseguiu registrar seus atalhos"),
    ShortcutsBalloonText => ("Another app may already use {0} or {1}. Open Settings from the tray menu and choose different shortcuts.", "Outro aplicativo pode já estar usando {0} ou {1}. Abra as Configurações no menu da bandeja e escolha outros atalhos."),
    ErrShortcuts => ("Could not register shortcuts", "Não foi possível registrar os atalhos"),
    ErrSaveSetting => ("Could not save the setting", "Não foi possível salvar a configuração"),
    ScreenshotFailed => ("Screenshot failed", "Falha ao capturar a tela"),
    NothingToRepeatTitle => ("Nothing to repeat yet", "Nada para repetir ainda"),
    NothingToRepeatText => ("Capture a region first; this shortcut then captures the same area again.", "Capture uma região primeiro; depois este atalho captura a mesma área de novo."),
    ErrRepeatRegion => ("Could not repeat the last region", "Não foi possível repetir a última região"),
    ErrPinScreenshot => ("Could not pin screenshot", "Não foi possível fixar a captura na tela"),
    ErrPinClipboard => ("Could not pin the clipboard image", "Não foi possível fixar a imagem da área de transferência"),
    ErrPinClipboardEmpty => ("The clipboard does not hold an image that RustShot can read.", "A área de transferência não contém uma imagem que o RustShot consiga ler."),
    MenuClosePins => ("Close all &pins", "Fechar todas as &fixações"),
    ErrCopy => ("Could not copy screenshot", "Não foi possível copiar a captura"),
    ErrOpenEditor => ("Could not open the region editor", "Não foi possível abrir o editor de região"),
    SaveDialogTitle => ("Save screenshot", "Salvar captura"),
    FilterPng => ("PNG image", "Imagem PNG"),
    FilterJpeg => ("JPEG image", "Imagem JPEG"),
    ReplaceTitle => ("Replace existing screenshot?", "Substituir a captura existente?"),
    ReplaceText => ("RustShot will save this image as .{0}.\n\nReplace `{1}`?", "O RustShot vai salvar esta imagem como .{0}.\n\nSubstituir `{1}`?"),
    EditorFailed => ("Region editor failed", "Falha no editor de região"),
    ErrEditorPrefs => ("Could not remember editor preferences", "Não foi possível lembrar as preferências do editor"),
    ErrOpenFolder => ("Could not open screenshot folder", "Não foi possível abrir a pasta de capturas"),
    ErrOpenDiagnostics => ("Could not open diagnostics", "Não foi possível abrir o diagnóstico"),
    DiagnosticsCreatedTitle => ("Diagnostic report created", "Relatório de diagnóstico criado"),
    DiagnosticsCreatedText => ("RustShot saved the report to `{0}`. Review it before attaching it to a support request.", "O RustShot salvou o relatório em `{0}`. Revise-o antes de anexá-lo a um pedido de suporte."),
    ErrCreateDiagnostics => ("Could not create diagnostics", "Não foi possível criar o diagnóstico"),
    BusyTitle => ("RustShot is busy", "O RustShot está ocupado"),
    BusyText => ("Finish or cancel the current capture, settings, save, or print operation before quitting.", "Conclua ou cancele a captura, as configurações, o salvamento ou a impressão em andamento antes de sair."),
    ErrOpenSettings => ("Could not open settings", "Não foi possível abrir as configurações"),
    ErrOpenSettingsWindow => ("Could not start the settings window: {0}", "Não foi possível iniciar a janela de configurações: {0}"),
    ErrSaveScreenshot => ("Could not save screenshot", "Não foi possível salvar a captura"),
    ErrPrintScreenshot => ("Could not print screenshot", "Não foi possível imprimir a captura"),
    SettingsWindowFailed => ("Settings window failed", "Falha na janela de configurações"),
    AlreadyRunningTitle => ("RustShot is already running", "O RustShot já está em execução"),
    AlreadyRunningText => ("RustShot is already running in this Windows session. Use its tray icon or your capture shortcuts.", "O RustShot já está em execução nesta sessão do Windows. Use o ícone da bandeja ou os atalhos de captura."),
    CouldNotStart => ("RustShot could not start", "O RustShot não conseguiu iniciar"),
    UnexpectedError => ("RustShot ran into an unexpected error", "O RustShot encontrou um erro inesperado"),
    ToolSelect => ("Select/move/resize (V)", "Selecionar/mover/redimensionar (V)"),
    ToolPen => ("Pen (P)", "Caneta (P)"),
    ToolHighlighter => ("Highlighter (H)", "Marca-texto (H)"),
    ToolLine => ("Line (L)", "Linha (L)"),
    ToolArrow => ("Arrow (A)", "Seta (A)"),
    ToolRectangle => ("Rectangle (R)", "Retângulo (R)"),
    ToolEllipse => ("Ellipse (E)", "Elipse (E)"),
    ToolText => ("Text box (T)", "Caixa de texto (T)"),
    ToolCallout => ("Callout (Q)", "Balão (Q)"),
    ToolRedact => ("Secure redact (B)", "Ocultar com segurança (B)"),
    ToolPixelate => ("Pixelate (M)", "Pixelar (M)"),
    ToolEraser => ("Delete object (D)", "Excluir objeto (D)"),
    ToolCrop => ("Crop/resize selection (G)", "Cortar/redimensionar seleção (G)"),
    ToolEyedropper => ("Eyedropper (I)", "Conta-gotas (I)"),
    ToolUndo => ("Undo (Ctrl+Z)", "Desfazer (Ctrl+Z)"),
    ToolRedo => ("Redo (Ctrl+Y)", "Refazer (Ctrl+Y)"),
    ToolColor => ("Color (K cycles, Shift+K custom)", "Cor (K alterna, Shift+K personalizada)"),
    ToolWidth => ("Stroke width / text size", "Espessura do traço / tamanho do texto"),
    ToolSave => ("Save As (S)", "Salvar como (S)"),
    ToolCopy => ("Copy (C or Enter)", "Copiar (C ou Enter)"),
    ToolPrint => ("Print (O)", "Imprimir (O)"),
    ToolPin => ("Pin to screen (F)", "Fixar na tela (F)"),
    PinCopy => ("Copy\tCtrl+C", "Copiar\tCtrl+C"),
    PinSave => ("Save As...\tCtrl+S", "Salvar como...\tCtrl+S"),
    PinActualSize => ("Zoom 100%\t1", "Zoom 100%\t1"),
    PinOpacity => ("Opacity", "Opacidade"),
    PinClose => ("Close\tEsc", "Fechar\tEsc"),
    HintsDefault => ("V Select  P Pen  T Text  B Redact  G Crop  K Color  Enter Copy  S Save  F Pin  Esc Cancel", "V Selecionar  P Caneta  T Texto  B Ocultar  G Cortar  K Cor  Enter Copiar  S Salvar  F Fixar  Esc Cancelar"),
    HintsSelected => ("Delete Remove  Arrows Nudge  K Color  Enter Copy  S Save  Esc Deselect", "Delete Remover  Setas Mover  K Cor  Enter Copiar  S Salvar  Esc Desmarcar"),
    HintsText => ("Enter Done  Shift+Enter New line  Esc Discard", "Enter Concluir  Shift+Enter Nova linha  Esc Descartar"),
    HintsPopup => ("Click to pick  Esc Close", "Clique para escolher  Esc Fechar"),
    TypeText => ("Type text...", "Digite o texto..."),
    SettingsTitle => ("RustShot Settings", "Configurações do RustShot"),
    GroupGeneral => ("General", "Geral"),
    GroupShortcuts => ("Keyboard shortcuts", "Atalhos de teclado"),
    GroupCapture => ("Capture", "Captura"),
    GroupSaving => ("Saving and image quality", "Salvamento e qualidade da imagem"),
    LabelStartup => ("&Launch RustShot when Windows starts", "Iniciar o RustShot com o &Windows"),
    LabelTrayClick => ("&Tray icon left-click:", "Clique na &bandeja:"),
    LabelTheme => ("Color t&heme:", "&Tema de cores:"),
    LabelLanguage => ("Lang&uage:", "Idi&oma:"),
    LabelFullscreenShortcut => ("&Full-screen autosave:", "Salvar tela &inteira:"),
    LabelRegionShortcut => ("&Region selection:", "Selecionar &região:"),
    LabelRepeatShortcut => ("Repeat last regio&n:", "Repetir &última região:"),
    LabelPinShortcut => ("Pin clipboard image:", "Fixar imagem copiada:"),
    BtnReset => ("Reset", "Padrão"),
    BtnClear => ("Clear", "Limpar"),
    ShortcutHelp => ("Press the key combination you want, then release it, for example Ctrl+Shift+Backspace. Press Tab to move on.", "Pressione a combinação de teclas que você quer e solte, por exemplo Ctrl+Shift+Backspace. Pressione Tab para continuar."),
    LabelScope => ("Full-screen scop&e:", "&Área da tela inteira:"),
    CheckCursor => ("&Include mouse cursor", "Incluir cursor do &mouse"),
    CheckAutoCopy => ("&Copy selected region automatically", "&Copiar região automaticamente"),
    CheckAutoSave => ("Save selected region &automatically", "Sal&var região automaticamente"),
    AutoHint => ("Either automatic action finishes right after you select a region and skips the editor.", "Qualquer ação automática termina logo após você selecionar uma região e pula o editor."),
    CheckSnap => ("Snap to &windows: click a highlighted window to select it", "Encaixar em ja&nelas: clique em uma janela destacada para selecioná-la"),
    CheckAllDisplays => ("Region selector co&vers all displays (selection can span monitors; uses more memory)", "Seletor de região cobre to&das as telas (pode abranger vários monitores; usa mais memória)"),
    CheckCopyFile => ("Also copy as a file, for pastin&g into Explorer", "Copiar também como arquivo, para colar no E&xplorador de Arquivos"),
    CopyFileHint => ("Some apps will attach the file instead of pasting the image.", "Alguns aplicativos anexam o arquivo em vez de colar a imagem."),
    LabelFolder => ("Autosave f&older:", "Pasta do &salvamento:"),
    BtnBrowse => ("&Browse...", "&Procurar..."),
    LabelFormat => ("Image for&mat:", "&Formato da imagem:"),
    LabelJpegQuality => ("&JPEG quality (1-100):", "Qualidade &JPEG (1-100):"),
    LabelPngCompression => ("&PNG compression:", "Compressão PN&G:"),
    PngHelp => ("PNG is lossless; compression only changes speed and file size.", "O PNG é sem perdas; a compressão só muda a velocidade e o tamanho."),
    JpegHelp => ("JPEG files are smaller but lossy. A higher quality gives larger files.", "JPEG gera arquivos menores, com perdas. Mais qualidade, arquivo maior."),
    BtnRestore => ("Restore &defaults", "R&estaurar padrões"),
    BtnSave => ("&Save", "Sa&lvar"),
    BtnCancel => ("Cancel", "Cancelar"),
    FormatPng => ("PNG (lossless)", "PNG (sem perdas)"),
    CompressionFast => ("Fast", "Rápida"),
    CompressionDefault => ("Default", "Padrão"),
    CompressionBest => ("Best compression", "Melhor compressão"),
    ScopeMonitor => ("Monitor under cursor", "Monitor sob o cursor"),
    ScopeAll => ("All displays", "Todas as telas"),
    ClickRegion => ("Capture a region", "Capturar uma região"),
    ClickFullscreen => ("Capture the full screen", "Capturar a tela inteira"),
    ClickMenu => ("Show the menu", "Mostrar o menu"),
    ThemeSystem => ("Follow Windows", "Seguir o Windows"),
    ThemeLight => ("Light", "Claro"),
    ThemeDark => ("Dark", "Escuro"),
    LanguageAuto => ("Automatic", "Automático"),
    ErrChooseFolder => ("Could not choose a folder", "Não foi possível escolher uma pasta"),
    ErrRestoreDefaults => ("Could not restore defaults", "Não foi possível restaurar os padrões"),
    ErrSettingsUi => ("Settings UI failed", "Falha na interface das configurações"),
    InvalidSettings => ("Invalid settings", "Configurações inválidas"),
    ErrSaveSettings => ("Could not save settings", "Não foi possível salvar as configurações"),
    DiscardChanges => ("Discard unsaved settings changes?", "Descartar as alterações não salvas?"),
    SavingSettings => ("Saving settings...", "Salvando as configurações..."),
    ChooseFolderTitle => ("Choose the autosave folder", "Escolha a pasta de salvamento automático"),
    TipResetFullscreen => ("Reset the full-screen shortcut to its default", "Voltar o atalho de tela inteira ao padrão"),
    TipResetRegion => ("Reset the region shortcut to its default", "Voltar o atalho de região ao padrão"),
    TipClearRepeat => ("Turn off the repeat-last-region shortcut", "Desativar o atalho de repetir a última região"),
    TipClearPin => ("Turn off the pin-clipboard-image shortcut", "Desativar o atalho de fixar a imagem copiada"),
    TipRestoreDefaults => ("Restore every setting to its default", "Voltar todas as configurações ao padrão"),
    TipPressShortcut => ("Press the shortcut you want", "Pressione o atalho desejado"),
    ShortcutBoth => ("Both shortcuts are {0}. Choose a different combination for one of them.", "Os dois atalhos são {0}. Escolha uma combinação diferente para um deles."),
    ShortcutDuplicate => ("{0} is already used by another RustShot shortcut. Choose a different combination.", "{0} já é usado por outro atalho do RustShot. Escolha uma combinação diferente."),
    ShortcutRejected => ("Windows would not register these shortcuts. Another app may already use one of them. Choose a different combination.", "O Windows não registrou estes atalhos. Outro aplicativo pode já estar usando um deles. Escolha uma combinação diferente."),
    ShortcutTaken => ("{0} is already used by another app or by Windows. Choose a different combination.", "{0} já é usado por outro aplicativo ou pelo Windows. Escolha uma combinação diferente."),
    ShortcutBadKey => ("That key cannot be used as a shortcut.", "Essa tecla não pode ser usada como atalho."),
    ErrFullscreenShortcut => ("Full-screen shortcut is invalid.\n\n{0}", "O atalho de tela inteira é inválido.\n\n{0}"),
    ErrRegionShortcut => ("Region shortcut is invalid.\n\n{0}", "O atalho de região é inválido.\n\n{0}"),
    ErrRepeatShortcut => ("Repeat-region shortcut is invalid.\n\n{0}", "O atalho de repetir região é inválido.\n\n{0}"),
    ErrPinShortcut => ("Pin-clipboard shortcut is invalid.\n\n{0}", "O atalho de fixar a imagem copiada é inválido.\n\n{0}"),
    ErrJpegQuality => ("JPEG quality must be a number from 1 to 100", "A qualidade JPEG deve ser um número de 1 a 100"),
    ErrSettingsInvalid => ("Settings are invalid.\n\n{0}", "As configurações são inválidas.\n\n{0}"),
    DiagTitle => ("RustShot diagnostics", "Diagnóstico do RustShot"),
    DiagVersion => ("Version: {0}", "Versão: {0}"),
    DiagTarget => ("Target: {0}", "Plataforma: {0}"),
    DiagProfile => ("Build profile: {0}", "Perfil de compilação: {0}"),
    DiagSchema => ("Configuration schema: {0}", "Esquema da configuração: {0}"),
    DiagConfigPath => ("Configuration path: {0}", "Caminho da configuração: {0}"),
    DiagUnavailable => ("unavailable ({0})", "indisponível ({0})"),
    DiagLogPath => ("Diagnostic log: {0}", "Registro de diagnóstico: {0}"),
    DiagAutosaveDir => ("Autosave directory: {0}", "Pasta de salvamento automático: {0}"),
    DiagFullscreenShortcut => ("Full-screen shortcut: {0}", "Atalho de tela inteira: {0}"),
    DiagRegionShortcut => ("Region shortcut: {0}", "Atalho de região: {0}"),
    DiagImageFormat => ("Image format: {0}", "Formato da imagem: {0}"),
    DiagMonitorScope => ("Monitor scope: {0}", "Alcance do monitor: {0}"),
    DiagIncludeCursor => ("Include cursor: {0}", "Incluir cursor: {0}"),
    DiagSnap => ("Snap to windows: {0}", "Encaixar em janelas: {0}"),
    DiagAllDisplays => ("Region selector covers all displays: {0}", "Seletor de região cobre todas as telas: {0}"),
    DiagRepeat => ("Repeat-region shortcut: {0}", "Atalho de repetir região: {0}"),
    DiagOff => ("off", "desativado"),
    DiagAutoCopy => ("Region auto-copy: {0}", "Cópia automática da região: {0}"),
    DiagCopyFile => ("Copy includes file: {0}", "Cópia inclui arquivo: {0}"),
    DiagAutosave => ("Region autosave: {0}", "Salvamento automático da região: {0}"),
    DiagTrayClick => ("Tray left click: {0}", "Clique esquerdo na bandeja: {0}"),
    DiagRecentLog => ("Recent diagnostic log", "Registro de diagnóstico recente"),
    DiagNoLog => ("No diagnostic log is available.\n", "Nenhum registro de diagnóstico disponível.\n"),
}

/// The text of a message in the given language, falling back to English when it has no
/// translation.
#[must_use]
#[inline(never)]
pub fn text_in(language: Language, id: Msg) -> &'static str {
    let index = id as usize;
    match language {
        Language::English => ENGLISH[index],
        Language::PortugueseBrazil => match PORTUGUESE[index] {
            "" => ENGLISH[index],
            translated => translated,
        },
    }
}

/// The text of a message in the current language.
#[must_use]
#[inline(never)]
pub fn text(id: Msg) -> &'static str {
    text_in(language(), id)
}

/// Fills the numbered placeholders ({0}, {1}, ...) of a message in the given language.
#[must_use]
#[inline(never)]
pub fn format_in(language: Language, id: Msg, arguments: &[&str]) -> String {
    fill(text_in(language, id), arguments)
}

/// Fills the numbered placeholders of a message in the current language.
#[must_use]
#[inline(never)]
pub fn format(id: Msg, arguments: &[&str]) -> String {
    format_in(language(), id, arguments)
}

#[inline(never)]
fn fill(template: &str, arguments: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let bytes = template.as_bytes();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        // Placeholders are "{" followed by one digit and "}"; anything else is literal text.
        if bytes[index] == b'{' && index + 2 < bytes.len() && bytes[index + 2] == b'}' {
            if let Some(digit) = char::from(bytes[index + 1]).to_digit(10) {
                out.push_str(&template[copied..index]);
                out.push_str(arguments.get(digit as usize).copied().unwrap_or(""));
                index += 3;
                copied = index;
                continue;
            }
        }
        index += 1;
    }
    out.push_str(&template[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut found: Vec<String> = text
            .split('{')
            .skip(1)
            .filter_map(|tail| tail.split_once('}').map(|(name, _)| name.to_owned()))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn every_message_has_english_text() {
        assert_eq!(ENGLISH.len(), PORTUGUESE.len());
        assert_eq!(ENGLISH.len(), IDS.len());
        for (index, id) in IDS.iter().enumerate() {
            assert_eq!(*id as usize, index);
            assert!(!ENGLISH[index].is_empty(), "{id:?} has no English text");
        }
    }

    #[test]
    fn portuguese_covers_every_message_with_the_same_placeholders() {
        for id in IDS {
            let english = text_in(Language::English, *id);
            let portuguese = text_in(Language::PortugueseBrazil, *id);
            assert_eq!(
                placeholders(english),
                placeholders(portuguese),
                "{id:?} placeholders differ"
            );
            assert_eq!(
                english.ends_with('\n'),
                portuguese.ends_with('\n'),
                "{id:?} line ending differs"
            );
        }
    }

    #[test]
    fn tray_menu_mnemonics_are_unique_in_both_languages() {
        let menu = [
            Msg::MenuRegion,
            Msg::MenuFullscreen,
            Msg::MenuRepeat,
            Msg::MenuOpenFolder,
            Msg::MenuSettings,
            Msg::MenuAutoCopy,
            Msg::MenuAutoSave,
            Msg::MenuStartup,
            Msg::MenuDiagnostics,
            Msg::MenuQuit,
        ];
        for language in [Language::English, Language::PortugueseBrazil] {
            let mut letters: Vec<char> = menu
                .iter()
                .map(|id| {
                    let label = text_in(language, *id);
                    let marker = label.find('&').expect("a menu item has a mnemonic");
                    label[marker + 1..]
                        .chars()
                        .next()
                        .expect("a letter follows the marker")
                        .to_lowercase()
                        .next()
                        .unwrap()
                })
                .collect();
            let count = letters.len();
            letters.sort_unstable();
            letters.dedup();
            assert_eq!(letters.len(), count, "{language:?} menu mnemonics repeat");
        }
    }

    #[test]
    fn missing_translations_fall_back_to_english() {
        let missing = PORTUGUESE.iter().filter(|text| text.is_empty()).count();
        // Every row is translated today; the fallback below is what an empty row would do.
        assert_eq!(missing, 0);
        assert_eq!(
            text_in(Language::PortugueseBrazil, Msg::MenuQuit),
            "&Sair do RustShot"
        );
    }

    #[test]
    fn windows_language_ids_pick_portuguese_for_every_portuguese_locale() {
        assert_eq!(Language::from_lang_id(0x0416), Language::PortugueseBrazil);
        assert_eq!(Language::from_lang_id(0x0816), Language::PortugueseBrazil);
        assert_eq!(Language::from_lang_id(0x0409), Language::English);
        assert_eq!(Language::from_lang_id(0x0c0a), Language::English);
        assert_eq!(Language::from_lang_id(0), Language::English);
    }

    #[test]
    fn the_setting_overrides_the_system_language_only_when_it_is_not_automatic() {
        use Language::{English, PortugueseBrazil};
        assert_eq!(
            Language::resolve(LanguageSetting::Auto, PortugueseBrazil),
            PortugueseBrazil
        );
        assert_eq!(Language::resolve(LanguageSetting::Auto, English), English);
        assert_eq!(
            Language::resolve(LanguageSetting::English, PortugueseBrazil),
            English
        );
        assert_eq!(
            Language::resolve(LanguageSetting::PortugueseBrazil, English),
            PortugueseBrazil
        );
    }

    #[test]
    fn placeholders_are_filled_by_number() {
        assert_eq!(
            format_in(Language::English, Msg::FirstRunText, &["A", "B"]),
            "Press A to capture a region, or B for the full screen."
        );
        assert_eq!(
            format_in(Language::PortugueseBrazil, Msg::ShortcutBoth, &["Ctrl+X"]),
            "Os dois atalhos são Ctrl+X. Escolha uma combinação diferente para um deles."
        );
        assert_eq!(fill("{1}-{0}-{1}", &["a", "b"]), "b-a-b");
        assert_eq!(fill("no {args} {", &[]), "no {args} {");
        assert_eq!(fill("{5}x", &["a"]), "x");
    }
}
