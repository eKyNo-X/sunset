//! The launcher's words in the ten languages of the game's menu (larp's locales): English by default,
//! the choice kept in the launcher's settings (`lang`). `{}` in a text takes the arguments in order.

/// The languages, by code, with their own names.
pub const LANGS: [(&str, &str); 10] = [
    ("en", "English"), ("fr", "Français"), ("de", "Deutsch"), ("es", "Español"), ("pl", "Polski"),
    ("pt-BR", "Português (Brasil)"), ("ru", "Русский"), ("tr", "Türkçe"), ("zh-CN", "简体中文"), ("zh-TW", "繁體中文"),
];

static LANG: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set(index: usize) { LANG.store(index.min(LANGS.len() - 1), std::sync::atomic::Ordering::Relaxed); }
pub fn current() -> usize { LANG.load(std::sync::atomic::Ordering::Relaxed) }
pub fn index_of(code: &str) -> usize { LANGS.iter().position(|l| l.0 == code).unwrap_or(0) }

/// The text of `key` in the current language (English where a language lacks it).
pub fn t(key: &str) -> &'static str {
    let row = TEXTS.iter().find(|r| r.0 == key).map(|r| r.1).unwrap_or([""; 10]);
    let s = row[current()];
    if s.is_empty() { row[0] } else { s }
}

/// `t(key)` with each `{}` replaced by the next argument.
pub fn tf(key: &str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = t(key);
    for a in args {
        match rest.find("{}") {
            Some(i) => { out.push_str(&rest[..i]); out.push_str(a); rest = &rest[i + 2..]; }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

// en, fr, de, es, pl, pt-BR, ru, tr, zh-CN, zh-TW
type Row = (&'static str, [&'static str; 10]);
const TEXTS: &[Row] = &[
    ("language", ["Language", "Langue", "Sprache", "Idioma", "Język", "Idioma", "Язык", "Dil", "语言", "語言"]),
    ("binary", ["Binary", "Binaire", "Programm", "Binario", "Plik wykonywalny", "Binário", "Исполняемый файл", "İkili dosya", "程序", "程式"]),
    ("refresh", ["Refresh", "Actualiser", "Aktualisieren", "Actualizar", "Odśwież", "Atualizar", "Обновить", "Yenile", "刷新", "重新整理"]),
    ("logs", ["Logs", "Journaux", "Protokolle", "Registros", "Dzienniki", "Registros", "Журналы", "Günlükler", "日志", "記錄"]),
    ("bench", ["test bench", "banc de test", "Testumgebung", "banco de pruebas", "stanowisko testowe", "bancada de testes", "тестовый стенд", "test düzeneği", "测试台", "測試台"]),
    ("no_binary_listed", ["no binary found", "aucun binaire trouvé", "kein Programm gefunden", "ningún binario encontrado", "nie znaleziono pliku", "nenhum binário encontrado", "исполняемый файл не найден", "ikili dosya bulunamadı", "未找到程序", "找不到程式"]),
    ("game", ["Game", "Jeu", "Spiel", "Juego", "Gra", "Jogo", "Игра", "Oyun", "游戏", "遊戲"]),
    ("game_hint", ["path of the game's executable (the dump's .exe)", "chemin de l'exécutable du jeu (.exe du dump)", "Pfad der ausführbaren Datei des Spiels (die .exe des Dumps)", "ruta del ejecutable del juego (el .exe del volcado)", "ścieżka pliku wykonywalnego gry (.exe ze zrzutu)", "caminho do executável do jogo (o .exe do dump)", "путь к исполняемому файлу игры (.exe из дампа)", "oyunun çalıştırılabilir dosyasının yolu (dökümün .exe'si)", "游戏可执行文件的路径（转储中的 .exe）", "遊戲執行檔的路徑（傾印中的 .exe）"]),
    ("libs", ["Libraries", "Bibliothèques", "Bibliotheken", "Bibliotecas", "Biblioteki", "Bibliotecas", "Библиотеки", "Kütüphaneler", "库", "函式庫"]),
    ("libs_hint", ["folder of vkd3d-proton, SDL3, DXC", "dossier de vkd3d-proton, SDL3, DXC", "Ordner von vkd3d-proton, SDL3, DXC", "carpeta de vkd3d-proton, SDL3, DXC", "folder vkd3d-proton, SDL3, DXC", "pasta do vkd3d-proton, SDL3, DXC", "папка vkd3d-proton, SDL3, DXC", "vkd3d-proton, SDL3, DXC klasörü", "vkd3d-proton、SDL3、DXC 所在文件夹", "vkd3d-proton、SDL3、DXC 所在資料夾"]),
    ("play", ["Play", "Jouer", "Spielen", "Jugar", "Graj", "Jogar", "Играть", "Oyna", "开始游戏", "開始遊戲"]),
    ("display", ["Display", "Affichage", "Anzeige", "Pantalla", "Ekran", "Tela", "Экран", "Ekran", "显示", "顯示"]),
    ("aspect", ["Aspect ratio", "Format d'image", "Seitenverhältnis", "Relación de aspecto", "Proporcje obrazu", "Proporção", "Соотношение сторон", "En boy oranı", "宽高比", "長寬比"]),
    ("aspect_auto", ["Auto (screen)", "Auto (écran)", "Auto (Bildschirm)", "Auto (pantalla)", "Auto (monitor)", "Auto (tela)", "Авто (экран)", "Otomatik (ekran)", "自动（屏幕）", "自動（螢幕）"]),
    ("resolution", ["Resolution", "Résolution", "Auflösung", "Resolución", "Rozdzielczość", "Resolução", "Разрешение", "Çözünürlük", "分辨率", "解析度"]),
    ("res_default", ["Format's own", "Du format", "Vom Format", "Del formato", "Z formatu", "Do formato", "По формату", "Biçime göre", "随比例", "依比例"]),
    ("picture", ["Picture", "Image", "Bild", "Imagen", "Obraz", "Imagem", "Изображение", "Görüntü", "画面", "畫面"]),
    ("upscaler", ["Upscaler", "Upscaler", "Hochskalierung", "Escalado", "Skalowanie", "Upscaler", "Масштабирование", "Ölçekleyici", "超分辨率", "超解析度"]),
    ("none", ["None", "Aucun", "Keine", "Ninguno", "Brak", "Nenhum", "Нет", "Yok", "无", "無"]),
    ("mode", ["Mode", "Mode", "Modus", "Modo", "Tryb", "Modo", "Режим", "Mod", "模式", "模式"]),
    ("quality", ["Quality", "Qualité", "Qualität", "Calidad", "Jakość", "Qualidade", "Качество", "Kalite", "质量", "品質"]),
    ("balanced", ["Balanced", "Équilibré", "Ausgewogen", "Equilibrado", "Zrównoważony", "Equilibrado", "Баланс", "Dengeli", "平衡", "平衡"]),
    ("performance", ["Performance", "Performance", "Leistung", "Rendimiento", "Wydajność", "Desempenho", "Производительность", "Performans", "性能", "效能"]),
    ("ultra_perf", ["Ultra perf.", "Ultra perf.", "Ultra-Leistung", "Ultra rend.", "Ultra wyd.", "Ultra desemp.", "Ультра произв.", "Ultra perf.", "极致性能", "極致效能"]),
    ("native", ["Native", "Natif", "Nativ", "Nativo", "Natywny", "Nativo", "Нативное", "Yerel", "原生", "原生"]),
    ("dlss_model", ["DLSS model", "Modèle DLSS", "DLSS-Modell", "Modelo DLSS", "Model DLSS", "Modelo DLSS", "Модель DLSS", "DLSS modeli", "DLSS 模型", "DLSS 模型"]),
    ("frame_rate", ["Frame rate", "Images/s", "Bildrate", "Fotogramas/s", "Klatki/s", "Quadros/s", "Кадры/с", "Kare hızı", "帧率", "幀率"]),
    ("unlocked", ["Unlocked", "Libre", "Frei", "Libre", "Bez limitu", "Livre", "Без ограничения", "Sınırsız", "不限", "不限"]),
    ("frame_gen", ["Frame generation", "Génération d'images", "Bildgenerierung", "Generación de fotogramas", "Generowanie klatek", "Geração de quadros", "Генерация кадров", "Kare üretimi", "帧生成", "幀生成"]),
    ("off", ["Off", "Non", "Aus", "No", "Wył.", "Não", "Выкл.", "Kapalı", "关", "關"]),
    ("rt", ["Ray tracing", "Lancer de rayons", "Raytracing", "Trazado de rayos", "Śledzenie promieni", "Ray tracing", "Трассировка лучей", "Işın izleme", "光线追踪", "光線追蹤"]),
    ("hardware", ["hardware", "matériel", "Hardware", "por hardware", "sprzętowe", "por hardware", "аппаратная", "donanım", "硬件", "硬體"]),
    ("game_lang", ["Game language", "Langue du jeu", "Spielsprache", "Idioma del juego", "Język gry", "Idioma do jogo", "Язык игры", "Oyun dili", "游戏语言", "遊戲語言"]),
    ("game_lang_system", ["System's", "Celle du système", "Systemsprache", "La del sistema", "Systemowy", "A do sistema", "Системный", "Sistem dili", "系统语言", "系統語言"]),
    ("vram", ["Video memory", "Mémoire vidéo", "Videospeicher", "Memoria de vídeo", "Pamięć wideo", "Memória de vídeo", "Видеопамять", "Video belleği", "显存", "顯示記憶體"]),
    ("vram_low", ["reduced (Series S profile, for 8 GB cards)", "réduite (profil Series S, cartes de 8 Go)", "reduziert (Series-S-Profil, für 8-GB-Karten)", "reducida (perfil Series S, tarjetas de 8 GB)", "zmniejszona (profil Series S, karty 8 GB)", "reduzida (perfil Series S, placas de 8 GB)", "уменьшенная (профиль Series S, карты 8 ГБ)", "azaltılmış (Series S profili, 8 GB kartlar)", "降低（Series S 配置，8 GB 显卡）", "降低（Series S 設定，8 GB 顯示卡）"]),
    ("controls", ["Controls", "Contrôles", "Steuerung", "Controles", "Sterowanie", "Controles", "Управление", "Kontroller", "控制", "控制"]),
    ("controls_game", ["Game", "Jeu", "Spiel", "Juego", "Gra", "Jogo", "Игра", "Oyun", "游戏", "遊戲"]),
    ("mnk", ["Mouse and keyboard", "Clavier et souris", "Maus und Tastatur", "Ratón y teclado", "Mysz i klawiatura", "Mouse e teclado", "Мышь и клавиатура", "Fare ve klavye", "键盘和鼠标", "鍵盤和滑鼠"]),
    ("pad", ["Gamepad", "Manette", "Controller", "Mando", "Pad", "Controle", "Геймпад", "Oyun kumandası", "手柄", "手把"]),
    ("vehicles", ["Vehicles", "Véhicules", "Fahrzeuge", "Vehículos", "Pojazdy", "Veículos", "Транспорт", "Araçlar", "载具", "載具"]),
    ("kb_drive", ["keyboard driving (forward and back: the movement keys)", "conduite au clavier (avancer et reculer : touches de déplacement)", "Fahren mit der Tastatur (vor und zurück: die Bewegungstasten)", "conducción con teclado (avanzar y retroceder: teclas de movimiento)", "jazda z klawiatury (przód i tył: klawisze ruchu)", "dirigir pelo teclado (frente e ré: teclas de movimento)", "вождение с клавиатуры (вперёд и назад: клавиши движения)", "klavyeyle sürüş (ileri ve geri: hareket tuşları)", "键盘驾驶（前进和后退：移动键）", "鍵盤駕駛（前進與後退：移動鍵）"]),
    ("keyboard", ["Keyboard", "Clavier", "Tastatur", "Teclado", "Klawiatura", "Teclado", "Клавиатура", "Klavye", "键盘", "鍵盤"]),
    ("f1_note", ["All these settings can be changed in the game (F1).", "Tous ces réglages restent modifiables en jeu (F1).", "Alle diese Einstellungen lassen sich im Spiel ändern (F1).", "Todos estos ajustes se pueden cambiar en el juego (F1).", "Wszystkie te ustawienia można zmienić w grze (F1).", "Todas essas opções podem ser mudadas no jogo (F1).", "Все эти настройки можно изменить в игре (F1).", "Bu ayarların hepsi oyunda değiştirilebilir (F1).", "所有这些设置都可以在游戏中更改（F1）。", "所有這些設定都可以在遊戲中變更（F1）。"]),
    ("saves", ["Saves", "Sauvegardes", "Spielstände", "Partidas guardadas", "Zapisy", "Saves", "Сохранения", "Kayıtlar", "存档", "存檔"]),
    ("save_set", ["Save set", "Jeu de sauvegardes", "Spielstand", "Partida", "Zestaw zapisów", "Conjunto de saves", "Набор сохранений", "Kayıt seti", "存档组", "存檔組"]),
    ("last_write", ["Last written", "Dernière écriture", "Zuletzt geschrieben", "Última escritura", "Ostatni zapis", "Última gravação", "Последняя запись", "Son yazma", "最后写入", "最後寫入"]),
    ("mb", ["MB", "Mo", "MB", "MB", "MB", "MB", "МБ", "MB", "MB", "MB"]),
    ("files", ["Files", "Fichiers", "Dateien", "Archivos", "Pliki", "Arquivos", "Файлы", "Dosyalar", "文件", "檔案"]),
    ("size", ["Size", "Taille", "Größe", "Tamaño", "Rozmiar", "Tamanho", "Размер", "Boyut", "大小", "大小"]),
    ("copy_mine", ["Copy my game", "Copier ma partie", "Meinen Spielstand kopieren", "Copiar mi partida", "Kopiuj moją grę", "Copiar meu jogo", "Копировать мою игру", "Oyunumu kopyala", "复制我的存档", "複製我的存檔"]),
    ("restore", ["Restore the selection", "Restaurer la sélection", "Auswahl wiederherstellen", "Restaurar la selección", "Przywróć zaznaczone", "Restaurar a seleção", "Восстановить выбранное", "Seçileni geri yükle", "恢复所选", "還原所選"]),
    ("open_folder", ["Open the folder", "Ouvrir le dossier", "Ordner öffnen", "Abrir la carpeta", "Otwórz folder", "Abrir a pasta", "Открыть папку", "Klasörü aç", "打开文件夹", "開啟資料夾"]),
    ("mine_note", ["My game: the settings above are saved in my profile.", "Ma partie : les réglages ci-dessus sont enregistrés dans mon profil.", "Mein Spielstand: Die Einstellungen oben werden in meinem Profil gespeichert.", "Mi partida: los ajustes de arriba se guardan en mi perfil.", "Moja gra: powyższe ustawienia zapisują się w moim profilu.", "Meu jogo: as opções acima ficam salvas no meu perfil.", "Моя игра: настройки выше сохраняются в моём профиле.", "Oyunum: yukarıdaki ayarlar profilime kaydedilir.", "我的存档：上面的设置保存在我的配置中。", "我的存檔：上面的設定儲存在我的設定檔中。"]),
    ("copy_note", ["Copy: played on the test profile, my game is not touched; progress and F1 settings are not kept at the next start.", "Copie : jouée sur le profil de test, ma partie n'est pas touchée ; la progression et les réglages F1 ne sont pas gardés au lancement suivant.", "Kopie: auf dem Testprofil gespielt, mein Spielstand bleibt unberührt; Fortschritt und F1-Einstellungen gehen beim nächsten Start verloren.", "Copia: se juega en el perfil de prueba, mi partida no se toca; el progreso y los ajustes de F1 no se conservan en el siguiente inicio.", "Kopia: grana na profilu testowym, moja gra pozostaje nietknięta; postęp i ustawienia F1 nie są zachowywane przy następnym uruchomieniu.", "Cópia: jogada no perfil de teste, meu jogo não é alterado; o progresso e os ajustes do F1 não são mantidos no próximo início.", "Копия: играется на тестовом профиле, моя игра не затрагивается; прогресс и настройки F1 не сохраняются до следующего запуска.", "Kopya: test profilinde oynanır, oyunuma dokunulmaz; ilerleme ve F1 ayarları bir sonraki başlatmada korunmaz.", "副本：在测试配置上运行，不会改动我的存档；进度和 F1 设置在下次启动时不保留。", "副本：在測試設定檔上執行，不會變動我的存檔；進度和 F1 設定在下次啟動時不保留。"]),
    ("my_game", ["My game (player profile)", "Ma partie (profil joueur)", "Mein Spielstand (Spielerprofil)", "Mi partida (perfil de jugador)", "Moja gra (profil gracza)", "Meu jogo (perfil do jogador)", "Моя игра (профиль игрока)", "Oyunum (oyuncu profili)", "我的存档（玩家配置）", "我的存檔（玩家設定檔）"]),
    ("copy_x", ["Copy {}", "Copie {}", "Kopie {}", "Copia {}", "Kopia {}", "Cópia {}", "Копия {}", "Kopya {}", "副本 {}", "副本 {}"]),
    ("run_x", ["Run {} at {}", "Run {} à {}", "Lauf {} bei {}", "Ejecución {} a {}", "Przebieg {} w {}", "Execução {} em {}", "Запуск {} на {}", "Çalıştırma {}, {}", "运行 {}，{}", "執行 {}，{}"]),
    ("no_binary", ["No binary found.", "Aucun binaire trouvé.", "Kein Programm gefunden.", "No se encontró ningún binario.", "Nie znaleziono pliku wykonywalnego.", "Nenhum binário encontrado.", "Исполняемый файл не найден.", "İkili dosya bulunamadı.", "未找到程序。", "找不到程式。"]),
    ("choose_game", ["Choose the game's executable.", "Choisissez l'exécutable du jeu.", "Wähle die ausführbare Datei des Spiels.", "Elige el ejecutable del juego.", "Wybierz plik wykonywalny gry.", "Escolha o executável do jogo.", "Выберите исполняемый файл игры.", "Oyunun çalıştırılabilir dosyasını seç.", "请选择游戏的可执行文件。", "請選擇遊戲的執行檔。"]),
    ("choose_save", ["Choose one of your saves to copy.", "Choisissez une de vos sauvegardes à copier.", "Wähle einen deiner Spielstände zum Kopieren.", "Elige una de tus partidas para copiar.", "Wybierz jeden ze swoich zapisów do skopiowania.", "Escolha um dos seus saves para copiar.", "Выберите сохранение для копирования.", "Kopyalamak için kayıtlarından birini seç.", "请选择要复制的存档。", "請選擇要複製的存檔。"]),
    ("save_col", ["Save", "Sauvegarde", "Spielstand", "Partida", "Zapis", "Save", "Сохранение", "Kayıt", "存档", "存檔"]),
    ("own_saves_note", ["Your saves, in the game's one saves folder. Pick the one to load in the game's own menu; here you copy and restore them one by one.", "Vos sauvegardes, dans l'unique dossier du jeu. Choisissez celle à charger dans le menu du jeu ; ici, vous les copiez et restaurez une par une.", "Deine Spielstände im einen Speicherordner des Spiels. Welcher geladen wird, wählst du im Menü des Spiels; hier kopierst und stellst du sie einzeln wieder her.", "Tus partidas, en la única carpeta del juego. Elige cuál cargar en el menú del juego; aquí las copias y restauras una a una.", "Twoje zapisy w jedynym folderze gry. Który wczytać, wybierasz w menu gry; tutaj kopiujesz i przywracasz je pojedynczo.", "Seus saves, na única pasta do jogo. Escolha qual carregar no menu do jogo; aqui você os copia e restaura um a um.", "Ваши сохранения в единственной папке игры. Какое загрузить, выбирается в меню игры; здесь их можно копировать и восстанавливать по одному.", "Kayıtların, oyunun tek kayıt klasöründe. Hangisinin yükleneceğini oyunun menüsünde seçersin; burada tek tek kopyalar ve geri yüklersin.", "你的存档位于游戏唯一的存档文件夹中。在游戏菜单中选择要加载的存档；在这里逐个复制和恢复。", "你的存檔位於遊戲唯一的存檔資料夾中。在遊戲選單中選擇要載入的存檔；在這裡逐一複製和還原。"]),
    ("copy_save", ["Copy this save", "Copier cette sauvegarde", "Diesen Spielstand kopieren", "Copiar esta partida", "Kopiuj ten zapis", "Copiar este save", "Копировать это сохранение", "Bu kaydı kopyala", "复制此存档", "複製此存檔"]),
    ("delete", ["Delete", "Supprimer", "Löschen", "Eliminar", "Usuń", "Excluir", "Удалить", "Sil", "删除", "刪除"]),
    ("deleted", ["Moved to the bin: {} ({}).", "Mise à la corbeille : {} ({}).", "In den Papierkorb verschoben: {} ({}).", "Movido a la papelera: {} ({}).", "Przeniesiono do kosza: {} ({}).", "Movido para a lixeira: {} ({}).", "Перемещено в корзину: {} ({}).", "Çöpe taşındı: {} ({}).", "已移至回收站：{}（{}）。", "已移至回收筒：{}（{}）。"]),
    ("cannot_delete", ["Only copies can be deleted.", "Seules les copies peuvent être supprimées.", "Nur Kopien lassen sich löschen.", "Solo se pueden eliminar las copias.", "Usuwać można tylko kopie.", "Só as cópias podem ser excluídas.", "Удалять можно только копии.", "Yalnızca kopyalar silinebilir.", "只能删除副本。", "只能刪除副本。"]),
    ("choose_copy", ["Choose a copy to restore.", "Choisissez une copie à restaurer.", "Wähle eine Kopie zum Wiederherstellen.", "Elige una copia para restaurar.", "Wybierz kopię do przywrócenia.", "Escolha uma cópia para restaurar.", "Выберите копию для восстановления.", "Geri yüklenecek bir kopya seç.", "请选择要恢复的副本。", "請選擇要還原的副本。"]),
    ("restore_first", ["Restore the copy first (it replaces your game; the old one is kept).", "Restaurez d'abord la copie (elle remplace votre partie, l'ancienne est gardée).", "Stelle zuerst die Kopie wieder her (sie ersetzt deinen Spielstand, der alte bleibt erhalten).", "Restaura primero la copia (reemplaza tu partida; la anterior se conserva).", "Najpierw przywróć kopię (zastąpi twoją grę, stara zostanie zachowana).", "Restaure a cópia primeiro (ela substitui seu jogo; o antigo é guardado).", "Сначала восстановите копию (она заменит вашу игру, старая сохранится).", "Önce kopyayı geri yükle (oyununun yerine geçer, eskisi saklanır).", "请先恢复副本（会替换你的存档，旧存档会保留）。", "請先還原副本（會取代你的存檔，舊存檔會保留）。"]),
    ("copied", ["Game copied ({}).", "Partie copiée ({}).", "Spielstand kopiert ({}).", "Partida copiada ({}).", "Gra skopiowana ({}).", "Jogo copiado ({}).", "Игра скопирована ({}).", "Oyun kopyalandı ({}).", "存档已复制（{}）。", "存檔已複製（{}）。"]),
    ("copy_failed", ["Copy failed: {}", "Copie ratée : {}", "Kopieren fehlgeschlagen: {}", "Error al copiar: {}", "Kopiowanie nie powiodło się: {}", "Falha ao copiar: {}", "Не удалось скопировать: {}", "Kopyalama başarısız: {}", "复制失败：{}", "複製失敗：{}"]),
    ("restored", ["Restored: {} (the old game is kept in {}).", "Restauré : {} (l'ancienne partie est gardée dans {}).", "Wiederhergestellt: {} (der alte Spielstand liegt in {}).", "Restaurado: {} (la partida anterior se guarda en {}).", "Przywrócono: {} (stara gra jest w {}).", "Restaurado: {} (o jogo antigo fica em {}).", "Восстановлено: {} (старая игра хранится в {}).", "Geri yüklendi: {} (eski oyun {} içinde saklı).", "已恢复：{}（旧存档保存在 {}）。", "已還原：{}（舊存檔保存在 {}）。"]),
    ("restore_failed", ["Restore failed: {}", "Restauration ratée : {}", "Wiederherstellen fehlgeschlagen: {}", "Error al restaurar: {}", "Przywracanie nie powiodło się: {}", "Falha ao restaurar: {}", "Не удалось восстановить: {}", "Geri yükleme başarısız: {}", "恢复失败：{}", "還原失敗：{}"]),
    ("settings_failed", ["Settings not written: {}", "Réglages non écrits : {}", "Einstellungen nicht geschrieben: {}", "Ajustes no guardados: {}", "Nie zapisano ustawień: {}", "Opções não gravadas: {}", "Настройки не записаны: {}", "Ayarlar yazılamadı: {}", "设置未写入：{}", "設定未寫入：{}"]),
    ("started", ["Started ({}).", "Lancé ({}).", "Gestartet ({}).", "Iniciado ({}).", "Uruchomiono ({}).", "Iniciado ({}).", "Запущено ({}).", "Başlatıldı ({}).", "已启动（{}）。", "已啟動（{}）。"]),
    ("start_failed", ["Start failed: {}", "Échec du lancement : {}", "Start fehlgeschlagen: {}", "Error al iniciar: {}", "Uruchomienie nie powiodło się: {}", "Falha ao iniciar: {}", "Не удалось запустить: {}", "Başlatma başarısız: {}", "启动失败：{}", "啟動失敗：{}"]),
    ("hdr_binary", ["binary", "binaire", "Programm", "binario", "plik", "binário", "файл", "ikili", "程序", "程式"]),
    ("hdr_branch", ["branch", "branche", "Zweig", "rama", "gałąź", "branch", "ветка", "dal", "分支", "分支"]),
    ("hdr_engine", ["engine", "moteur", "Engine", "motor", "silnik", "motor", "движок", "motor", "引擎", "引擎"]),
    ("hdr_base", ["base", "base", "Basis", "base", "baza", "base", "основа", "temel", "基础", "基礎"]),
    ("hdr_base_value", ["Sunset, native Linux", "Sunset, natif Linux", "Sunset, nativ unter Linux", "Sunset, nativo en Linux", "Sunset, natywnie na Linuksie", "Sunset, nativo no Linux", "Sunset, нативно в Linux", "Sunset, Linux'ta yerel", "Sunset，原生 Linux", "Sunset，原生 Linux"]),
];
