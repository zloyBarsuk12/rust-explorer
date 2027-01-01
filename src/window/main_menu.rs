use super::*;
use crate::lang::t;
use ContextAction::*;

pub(super) fn main_menu(section: u8, bindings: &str) -> ContextMenuState {
    let mut items = Vec::with_capacity(24);
    let mut add = |label, shortcut: &'static str, action| {
        let mut hint = shortcut;
        if let Some(key) = shortcut
            .strip_prefix("Ctrl+Shift+")
            .and_then(|s| s.bytes().next())
        {
            if let Some(i) = b"ABCDEGHLPRSTV".iter().position(|&x| x == key) {
                if let Some(&k) = bindings
                    .as_bytes()
                    .get(i)
                    .filter(|c| c.is_ascii_uppercase())
                {
                    hint = HINTS[(k - b'A') as usize];
                }
            }
        }
        items.push(ContextMenuItem {
            label,
            shortcut: hint,
            action,
            separator_above: false,
            danger: matches!(action, Trash | DeletePermanent),
        });
    };
    for (i, label) in [
        t("Диски и анализ", "Disks and analysis"),
        t("Файлы и папки", "Files and folders"),
        t("Правка", "Edit"),
        t("Выделение и ссылки", "Selection and links"),
        t("Переход и вкладки", "Navigation and tabs"),
        t("Вид и панели", "View and panes"),
        t("Инструменты", "Tools"),
        t("RustShot и запись", "RustShot and video"),
        t("Настройки", "Settings"),
        t("Сеть", "Network"),
    ]
    .into_iter()
    .enumerate()
    {
        add(
            label,
            if section == i as u8 { "●" } else { "›" },
            Section(i as u8),
        )
    }
    let cs = |k: u8| CommandKey(k as u16, true, true);
    let ctrl = |k: u8| CommandKey(k as u16, true, false);
    let key = |k: u8| CommandKey(k as u16, false, false);
    match section {
        0 => {
            add(t("Отключить или извлечь диск…","Disconnect or eject drive…"),"",PickDetach);
            add(t("Анализ занятого места", "Disk usage"), "", DiskTool(1));
            add(
                t(
                    "S.M.A.R.T. и сведения о диске",
                    "S.M.A.R.T. and drive details",
                ),
                "",
                DiskTool(5),
            );
            add(t("Точные дубликаты", "Exact duplicates"), "", DiskTool(2));
            add(t("Похожие фотографии", "Similar photos"), "", DiskTool(3));
            add(
                t("Сравнить и дополнить папки", "Compare and sync folders"),
                "",
                DiskTool(4),
            );
            add(
                t("Размер выделенного", "Selection size"),
                "Ctrl+Space",
                ctrl(32),
            );
            add(
                t("Инструменты диска", "Disk tools"),
                "Ctrl+Shift+I",
                cs(b'I'),
            );
        }
        1 => {
            add(t("Открыть", "Open"), "Enter", key(13));
            add(t("Быстрый просмотр", "Quick look"), "Space", key(32));
            add(t("Новая папка", "New folder"), "Ctrl+N", NewFolder);
            add(t("Текстовый файл", "Text file"), "", NewTextFile);
            add(
                t("Папки по списку", "Batch create folders"),
                "Ctrl+Shift+D",
                cs(b'D'),
            );
            add(t("Переименовать", "Rename"), "F2", Rename);
            add(
                t("Групповое переименование", "Batch rename"),
                "Ctrl+Shift+B",
                cs(b'B'),
            );
            add(t("Создать ZIP", "Create ZIP"), "", ZipArchive);
            add(t("Распаковать ZIP", "Extract ZIP"), "", ZipExtract);
            add(
                t("Контрольная сумма SHA-256", "SHA-256 checksum"),
                "",
                ComputeSha256,
            );
            add(t("Свойства", "Properties"), "Alt+Enter", Properties);
        }
        2 => {
            add(t("Отменить", "Undo"), "Ctrl+Z", ctrl(b'Z'));
            add(t("Повторить", "Redo"), "Ctrl+Y", ctrl(b'Y'));
            add(t("Копировать", "Copy"), "Ctrl+C", Copy);
            add(t("Вырезать", "Cut"), "Ctrl+X", Cut);
            add(t("Вставить", "Paste"), "Ctrl+V", Paste);
            add(t("Дублировать", "Duplicate"), "Ctrl+D", Duplicate);
            add(
                t("Очередь операций", "Operation queue"),
                "Ctrl+Q",
                ctrl(b'Q'),
            );
            add(
                t("Журнал операций", "Operation history"),
                "Ctrl+J",
                ctrl(b'J'),
            );
            add(t("В корзину", "Recycle"), "Del", Trash);
            add(
                t("Удалить навсегда", "Delete permanently"),
                "Shift+Del",
                DeletePermanent,
            );
        }
        3 => {
            add(t("Выделить всё", "Select all"), "Ctrl+A", ctrl(b'A'));
            add(
                t("Инвертировать выделение", "Invert selection"),
                "Ctrl+I",
                Invert,
            );
            add(t("Выделить по маске", "Select by mask"), "Ctrl+M", Mask);
            add(t("Копировать имя", "Copy name"), "", CopyName);
            add(t("Копировать путь", "Copy path"), "", CopyPath);
            add(
                t("Пути в кавычках", "Quoted paths"),
                "Ctrl+Shift+C",
                cs(b'C'),
            );
            add(
                t("Ссылки Markdown", "Markdown links"),
                "Ctrl+Shift+L",
                cs(b'L'),
            );
            add(
                t("Полка и буфер обмена", "Shelf and clipboard"),
                "Ctrl+Shift+Y",
                cs(b'Y'),
            );
        }
        4 => {
            add(t("Изменить путь", "Edit path"), "Ctrl+L", ctrl(b'L'));
            add(t("Поиск по имени", "Filter by name"), "Ctrl+F", FocusFilter);
            add(t("На уровень выше", "Parent folder"), "Backspace", key(8));
            add(t("В корень диска", "Drive root"), "Ctrl+\\", ctrl(0xdc));
            add(t("Новая вкладка", "New tab"), "Ctrl+T", ctrl(b'T'));
            add(t("Закрыть вкладку", "Close tab"), "Ctrl+W", ctrl(b'W'));
            add(t("Вернуть вкладку", "Reopen tab"), "Ctrl+Shift+T", cs(b'T'));
            add(t("История", "History"), "Ctrl+Shift+H", cs(b'H'));
            add(
                t("Рабочие пространства", "Workspaces"),
                "Ctrl+Shift+S",
                cs(b'S'),
            );
            add(t("В избранное / убрать", "Toggle favorite"), "", PinFolder);
        }
        5 => {
            add(t("Две панели", "Dual pane"), "", Dual);
            add(t("Сменить активную панель", "Switch pane"), "Tab", key(9));
            add(t("Сведения", "Inspector"), "", Details);
            add(t("Вид папки", "Folder view"), "Ctrl+Shift+V", cs(b'V'));
            add(t("Скрытые файлы", "Hidden files"), "Ctrl+H", ctrl(b'H'));
            add(t("Расширения", "Extensions"), "Ctrl+Shift+E", cs(b'E'));
            add(
                t("Недавние изменения", "Recent changes"),
                "Ctrl+Shift+R",
                cs(b'R'),
            );
            add(t("Обновить папку", "Refresh folder"), "", Refresh);
            add(
                t("Обновить / копировать в панель", "Refresh / copy to pane"),
                "F5",
                key(0x74),
            );
            add(
                t("Переместить в другую панель", "Move to other pane"),
                "F6",
                key(0x75),
            );
        }
        6 => {
            add("Launcher", "Ctrl+K", ctrl(b'K'));
            add(
                t("Быстрые действия", "Quick actions"),
                "Ctrl+Shift+A",
                cs(b'A'),
            );
            add(
                t("Метки и умные папки", "Tags and smart folders"),
                "Ctrl+Shift+G",
                cs(b'G'),
            );
            add(
                t("Интеграции и правила", "Integrations and rules"),
                "Ctrl+Shift+O",
                cs(b'O'),
            );
            add(t("Терминал", "Terminal"), "", OpenTerminal);
            add("PowerShell", "Ctrl+Shift+P", cs(b'P'));
            add(
                t("Показать в Проводнике Windows", "Show in Windows Explorer"),
                "",
                RevealWinExplorer,
            );
            add(
                t("Система и панель задач", "System and taskbar"),
                "Ctrl+Shift+F",
                cs(b'F'),
            );
        }
        7 => {
            add(
                t("Снимок области", "Capture region"),
                "Print Screen",
                Shot(0),
            );
            add(t("Снимок экрана", "Full screen"), "Ctrl+PrtSc", Shot(1));
            add(
                t("Запись области экрана", "Record region"),
                "Win+Shift+R",
                Shot(2),
            );
        }
        9 => {
            add(t("Обзор локальной сети", "Browse network"), "", BrowseNetwork);
            add(t("Открыть по имени или IP", "Open by name or IP"), "Ctrl+L", NetworkPath);
            add(t("Подключить сетевой диск…", "Map network drive…"), "", MapDrive);
            add(t("Отключить сетевой диск…", "Disconnect network drive…"), "", DisconnectDrive);
            add(t("Rust Cloud · Облачные диски…", "Rust Cloud · Cloud drives…"), "", Cloud);
            add(t("Подключить FTP / FTPS…", "Mount FTP / FTPS…"), "", FtpMount);
            add(t("Отключить FTP-диск…", "Disconnect FTP drive…"), "", FtpDisconnect);
        }
        _ => {
            add(
                t("Настройки Rust Explorer", "Explorer settings"),
                "Ctrl+,",
                ctrl(0xbc),
            );
            add(
                t("Сочетания клавиш", "Keyboard shortcuts"),
                "Ctrl+Shift+K",
                cs(b'K'),
            );
            add(
                t("Обслуживание и диагностика", "Maintenance and diagnostics"),
                "Ctrl+Shift+U",
                cs(b'U'),
            );
            add(t("Тема", "Theme"), "F3", key(0x72));
            add(t("Эффект фона", "Backdrop"), "F1", key(0x70));
            add(t("Увеличить текст", "Larger text"), "Ctrl++", ctrl(0xbb));
            add(t("Уменьшить текст", "Smaller text"), "Ctrl+−", ctrl(0xbd));
            add(t("Вернуть масштаб", "Reset scale"), "Ctrl+0", ctrl(b'0'));
            add(
                t("Тестовый список", "Benchmark list"),
                "Ctrl+F2",
                ctrl(0x71),
            );
        }
    }
    ContextMenuState {
        x: 12.,
        y: HEADER_TOTAL_H,
        target_path: None,
        target_is_dir: false,
        items,
        hover_idx: None,
    }
}
const HINTS: [&str; 26] = [
    "Ctrl+Shift+A",
    "Ctrl+Shift+B",
    "Ctrl+Shift+C",
    "Ctrl+Shift+D",
    "Ctrl+Shift+E",
    "Ctrl+Shift+F",
    "Ctrl+Shift+G",
    "Ctrl+Shift+H",
    "Ctrl+Shift+I",
    "Ctrl+Shift+J",
    "Ctrl+Shift+K",
    "Ctrl+Shift+L",
    "Ctrl+Shift+M",
    "Ctrl+Shift+N",
    "Ctrl+Shift+O",
    "Ctrl+Shift+P",
    "Ctrl+Shift+Q",
    "Ctrl+Shift+R",
    "Ctrl+Shift+S",
    "Ctrl+Shift+T",
    "Ctrl+Shift+U",
    "Ctrl+Shift+V",
    "Ctrl+Shift+W",
    "Ctrl+Shift+X",
    "Ctrl+Shift+Y",
    "Ctrl+Shift+Z",
];
#[test]
fn menu_binds_to_commands() {
    for i in 0..10 {
        let m = main_menu(i, "QBCDEGHLPRSTV");
        assert!(m.items.len() > 10);
        if i==0 {assert!(m.items.iter().any(|item|item.action==PickDetach));}
        if i==9 {
            for action in [BrowseNetwork,NetworkPath,MapDrive,DisconnectDrive,Cloud,FtpMount,FtpDisconnect] {
                assert!(m.items.iter().any(|item|item.action==action));
            }
        }
        assert_eq!(m.items.iter().filter(|x| x.shortcut == "●").count(), 1);
        if i == 6 {
            assert!(m
                .items
                .iter()
                .any(|x| x.shortcut == "Ctrl+Shift+Q" && x.action == CommandKey(65, true, true)));
        }
    }
}
