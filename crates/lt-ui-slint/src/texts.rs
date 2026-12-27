//! Every text of the app, in English and Russian. `{}` marks what [`fill`] puts in.

macro_rules! texts {
    ($($key:ident: $en:literal, $ru:literal;)*) => {
        pub struct Texts {
            $(pub $key: &'static str,)*
        }

        static EN: Texts = Texts { $($key: $en,)* };
        static RU: Texts = Texts { $($key: $ru,)* };

        impl Texts {
            /// The text the `.slint` files ask for by its name.
            pub fn get(&self, key: &str) -> Option<&'static str> {
                match key {
                    $(stringify!($key) => Some(self.$key),)*
                    _ => None,
                }
            }
        }

        #[cfg(test)]
        const KEYS: &[&str] = &[$(stringify!($key),)*];
    };
}

texts! {
    // Tray and notifications
    open: "Open", "Открыть";
    quit: "Quit", "Выйти";
    tray_stopped: "stopped", "остановлен";
    tray_working: "working", "работает";
    tray_attention: "needs attention", "нужно внимание";
    no_tray: "There is no tray icon, so closing this window quits the app. On GNOME, install and turn on the extension AppIndicator and KStatusNotifierItem Support, then restart Live Translate.",
        "Значка в трее нет, поэтому закрытие окна завершит программу. В GNOME установите и включите расширение AppIndicator and KStatusNotifierItem Support, затем перезапустите Live Translate.";
    row_failed: "{}: translation stopped", "{}: перевод остановился";
    voice_title: "Your voice is not translated", "Ваш голос идёт без перевода";
    voice_hears: "{} gets your voice without translation.", "{} получает ваш голос без перевода.";
    audio_lost_wait: "Translation goes on when it is back.", "Перевод продолжится, когда он вернётся.";

    // Words used on several screens
    start: "Start", "Старт";
    stop: "Stop", "Стоп";
    back: "Back", "Назад";
    next: "Next", "Далее";
    done: "Done", "Готово";
    close: "Close", "Закрыть";
    cancel: "Cancel", "Отмена";
    hide: "Hide", "Скрыть";
    settings: "Settings", "Настройки";
    choose: "Choose…", "Выберите…";
    free: "Free", "Бесплатный";
    paid: "Paid", "Платный";
    details: "Details: {}", "Подробности: {}";
    system_output: "System output", "Системный вывод";
    missing_device: "Device that is not connected", "Неподключённое устройство";
    language: "Translate into", "Переводить на";
    play_into: "Play translation into", "Куда выводить перевод";
    microphone: "Microphone", "Микрофон";
    search_again: "Search again", "Искать снова";
    searching: "Searching…", "Поиск…";

    // Main window
    profile: "Profile", "Профиль";
    connect_apps: "How to connect apps", "Как подключить";
    is_on: "Translating", "Переводит";
    is_starting: "Starting…", "Запускается…";
    is_attention: "Problem", "Проблема";
    is_off: "Ready", "Готов";
    is_all_off: "None selected", "Не выбрано";
    is_elsewhere: "Translation runs in another program", "Перевод запущен в другой программе";
    elsewhere_hint: "Stop it there first, for example in the terminal.", "Сначала остановите его там, например в терминале.";
    all_off_hint: "Switch on at least one translation below.", "Включите ниже хотя бы один перевод.";
    nothing_set_up: "Nothing is set up yet", "Пока ничего не настроено";
    nothing_set_up_hint: "A few questions, and translation is ready.", "Несколько вопросов, и перевод готов.";
    by_hand_hint: "Set up the first translation with these commands in the terminal.", "Настройте первый перевод этими командами в терминале.";
    command: "Command", "Команда";
    set_up: "Set up", "Настроить";
    microphone_on: "Your microphone is on for translation, even when the messenger mutes it.", "Переводчик слушает микрофон, даже если в мессенджере он выключен.";
    cost: "About ${} for this run (estimate)", "Примерно ${} за этот запуск (оценка)";
    cost_small: "Less than $0.01 for this run (estimate)", "Меньше $0.01 за этот запуск (оценка)";
    problem_config: "The settings file cannot be read", "Не удаётся прочитать файл настроек";
    problem_audio: "The sound system does not answer", "Звуковая система не отвечает";
    problem_start: "Translation did not start", "Перевод не запустился";
    problem_leftover: "Not everything could be removed", "Не всё удалось удалить";
    problem_restore: "The original sound may be too quiet", "Исходный звук может остаться тихим";
    problem_keys: "The saved keys cannot be read. Unlock your password storage.", "Не удаётся прочитать сохранённые ключи. Разблокируйте хранилище паролей.";

    // Rows
    i_hear: "I hear", "Я слышу";
    they_hear_me: "They hear me", "Меня слышат";
    translation: "Translation", "Перевод";
    switch_row: "{}: on or off", "{}: включить или выключить";
    find_language: "Type to search", "Введите название";
    nothing_found: "Nothing found", "Ничего не найдено";
    row_language: "{}: translate into", "{}: переводить на";
    row_more: "{}: options", "{}: параметры";
    route: "Sound path", "Путь звука";
    last_phrase: "Last phrase", "Последняя фраза";
    paid_key: "Paid key", "Платный ключ";
    free_key: "Free key", "Бесплатный ключ";
    paid_short: "paid key", "платный";
    free_short: "free key", "бесплатный";
    state_off: "Switched off", "Выключено";
    state_stopped: "Ready to start", "Готово к запуску";
    state_starting: "Starting…", "Запускается…";
    state_reconnecting: "Connection lost, connecting again…", "Связь потеряна, подключаемся снова…";
    state_waiting: "Ready, waiting for speech", "Готово, ждём речь";
    state_translating: "Translating", "Переводит";
    state_failed: "Stopped with an error", "Остановлено из-за ошибки";
    state_key_rejected: "The key was rejected", "Ключ отклонён";
    state_key_empty: "The key has no value", "У ключа нет значения";
    state_key_address: "The key needs your permission", "Для ключа нужно ваше разрешение";
    state_no_device: "The device is not connected", "Устройство не подключено";
    state_no_app_device: "The device for apps is missing", "Пропало устройство для программ";
    state_no_answer: "The translation service does not answer", "Сервис перевода не отвечает";
    state_nothing_connected: "No app is connected", "Ни одна программа не подключена";
    hint_key_rejected: "Paste a new key or choose another one.", "Вставьте новый ключ или выберите другой.";
    hint_key_empty: "Paste the key in settings.", "Вставьте ключ в настройках.";
    hint_key_address: "The address of the translation service has changed.", "Адрес сервиса перевода изменился.";
    hint_device: "Connect it or choose another device.", "Подключите его или выберите другое устройство.";
    hint_check_internet: "Check the internet connection.", "Проверьте подключение к интернету.";
    hint_original_heard: "You hear the original for now. Check the internet connection.", "Пока вы слышите оригинал. Проверьте подключение к интернету.";
    hint_voice_heard: "Others hear your own voice for now. Check the internet connection.", "Пока собеседники слышат ваш голос без перевода. Проверьте подключение к интернету.";
    hint_pick_output: "In the player or messenger, choose “{}” as the speaker.", "В плеере или мессенджере выберите динамик «{}».";
    hint_pick_microphone: "In the messenger, choose “{}” as the microphone.", "В мессенджере выберите микрофон «{}».";
    open_keys: "Open keys", "Открыть ключи";
    try_again: "Try again", "Попробовать снова";
    choose_device: "Choose a device", "Выбрать устройство";
    not_saved: "The change was not saved.", "Изменение не сохранено.";
    original_no_device: "The original has nowhere to play. Choose a device for this translation.", "Оригинал некуда выводить. Выберите устройство для этого перевода.";
    original_failed: "The original did not move to this device.", "Оригинал не переключился на это устройство.";
    output_device: "Output device", "Вывод звука";
    key: "API key", "API-ключ";
    original: "Original audio", "Оригинал";
    voice: "My own voice", "Мой голос";
    original_volume: "Original under the translation", "Оригинал под переводом";
    voice_volume: "Your own voice under the translation", "Ваш голос под переводом";
    original_on: "Play the original too", "Включить и оригинал";
    voice_on: "Let others hear your own voice too", "Передавать и ваш голос";
    remove_row: "Remove translation", "Удалить перевод";
    remove_row_ask: "Remove “{}”?", "Удалить «{}»?";
    remove_row_text: "Other translations stay as they are.", "Остальные переводы не изменятся.";
    remove: "Remove", "Удалить";

    // Adding a translation
    add_translation: "Add translation", "Добавить перевод";
    what_to_translate: "What to translate", "Что переводить";
    sound_of_app: "Sound of an app", "Звук программы";
    my_voice: "My voice, for others", "Мой голос, для собеседников";
    app_name: "Name", "Название";
    app_name_example: "For example, TV", "Например, Телевизор";
    uses_paid_key: "A paid key will be used.", "Будет использован платный ключ.";
    uses_free_key: "A free key will be used.", "Будет использован бесплатный ключ.";
    no_key: "First add a key in settings.", "Сначала добавьте ключ в настройках.";
    add: "Add", "Добавить";
    adding: "Adding…", "Добавляем…";
    added: "Translation added", "Перевод добавлен";
    not_added: "The translation was not added.", "Перевод не добавлен.";

    // How to connect apps
    normal_sound: "To return to normal sound, choose your usual speaker and microphone in the same place.", "Чтобы вернуть обычный звук, выберите там же свои обычные динамик и микрофон.";

    // Setup
    setup_title: "Setting up translation", "Настройка перевода";
    step_name: "Name of the new profile", "Название нового профиля";
    step_name_hint: "A profile is a set of translations, for example for work or for home.", "Профиль — это набор переводов, например для работы или для дома.";
    name_taken: "This name is taken.", "Это название уже занято.";
    step_key: "Key for the translation service", "Ключ для сервиса перевода";
    step_key_hint: "Google Gemini translates the speech. It needs a key.", "Речь переводит Google Gemini. Для этого нужен ключ.";
    key_checking: "Checking the key…", "Проверяем ключ…";
    key_none: "There is no working key yet. Get one and paste it below.", "Рабочего ключа пока нет. Получите его и вставьте ниже.";
    key_works: "Key “{}” works.", "Ключ «{}» работает.";
    key_rejected: "Key “{}” was rejected. Paste another one.", "Ключ «{}» отклонён. Вставьте другой.";
    key_not_checked: "Key “{}” was not checked. You can go on.", "Ключ «{}» не проверен. Можно продолжить.";
    key_rejected_short: "The key was rejected.", "Ключ отклонён.";
    key_not_checked_short: "The key was not checked.", "Ключ не проверен.";
    key_unusable: "The key cannot be used.", "Ключ нельзя использовать.";
    key_address: "The address of the translation service has changed. Allow sending key “{}” to:", "Адрес сервиса перевода изменился. Разрешите отправлять ключ «{}» по адресу:";
    allow: "Allow", "Разрешить";
    saved_key: "Saved key", "Сохранённый ключ";
    new_key: "New key", "Новый ключ";
    get_key: "Get key", "Получить ключ";
    paste_key: "Paste the key here", "Вставьте ключ сюда";
    key_goes_to: "The key will be sent to:\n{}", "Ключ будет отправлен сюда:\n{}";
    save_key: "Save and check", "Сохранить и проверить";
    free_note: "With a free key, Google may use audio and text to improve its products.", "С бесплатным ключом Google может использовать звук и текст для улучшения своих продуктов.";
    step_languages: "Languages", "Языки";
    my_language: "My language", "Мой язык";
    translate_speech: "Translate my speech for others", "Переводить мою речь для собеседников";
    their_language: "Language of others", "Язык собеседников";
    no_microphone: "No microphone was found. You can go on without it.", "Микрофон не найден. Можно продолжить без него.";
    step_output: "Where to play the translation", "Куда выводить перевод";
    no_output: "No speakers or headphones were found.", "Динамики и наушники не найдены.";
    output: "Speakers or headphones", "Динамики или наушники";
    voice_fallback: "If translation fails, the other side hears your voice without translation", "Если перевод пропадёт, собеседник услышит ваш голос без перевода";
    finish_setup: "Finish setup", "Завершить настройку";
    saving: "Saving…", "Сохраняем…";
    setup_stops_run: "Translation is on now. Finishing the setup stops it.", "Сейчас идёт перевод. Завершение настройки остановит его.";
    setup_failed: "The setup was not finished. Your answers are kept, try again.", "Настройка не завершена. Ответы сохранены, попробуйте снова.";
    step_finish: "Ready. One thing is left", "Готово. Остался один шаг";
    headphones: "Use headphones, so that the microphone does not hear the translation.", "Используйте наушники, чтобы микрофон не слышал перевод.";
    start_translation: "Start translation", "Запустить перевод";

    // Settings
    profiles: "Profiles", "Профили";
    another_profile: "Set up another profile", "Настроить ещё один профиль";
    delete: "Delete", "Удалить";
    delete_profile: "Delete profile {}", "Удалить профиль {}";
    delete_profile_ask: "Delete profile “{}”?", "Удалить профиль «{}»?";
    delete_profile_text: "Its translations are removed. The keys stay.", "Его переводы будут удалены. Ключи останутся.";
    deleting: "Deleting…", "Удаляем…";
    profile_not_deleted: "Profile “{}” was not deleted.", "Профиль «{}» не удалён.";
    keys: "Keys", "Ключи";
    key_saved: "saved", "сохранён";
    key_no_value: "no value", "нет значения";
    key_unreadable: "cannot be read", "не читается";
    key_needs_permission: "needs your permission", "нужно разрешение";
    check: "Check", "Проверить";
    replace: "Replace", "Заменить";
    check_key: "Check key {}", "Проверить ключ {}";
    replace_key: "Replace key {}", "Заменить ключ {}";
    remove_key: "Remove key {}", "Удалить ключ {}";
    remove_key_ask: "Remove key “{}”?", "Удалить ключ «{}»?";
    remove_key_text: "It is erased from this computer.", "Он будет стёрт с этого компьютера.";
    key_in_use: "The key was not removed, it is used by: {}. Choose another key there first.", "Ключ не удалён, его используют: {}. Сначала выберите там другой ключ.";
    key_not_removed: "The key was not removed.", "Ключ не удалён.";
    key_not_added: "Key “{}” was not added.", "Ключ «{}» не добавлен.";
    key_name: "Name of the key", "Название ключа";
    add_key: "Add key", "Добавить ключ";
    at_start: "At start", "При запуске";
    launch_at_login: "Open Live Translate when I log in", "Открывать Live Translate при входе в систему";
    start_last: "Start translation when Live Translate opens", "Запускать перевод при открытии Live Translate";
}

impl Texts {
    /// The table for a language code such as `ru`; English for the others.
    pub fn of(language: Option<&str>) -> &'static Self {
        if language == Some("ru") { &RU } else { &EN }
    }

    /// The name of a language; `name` is the English one.
    pub fn language_name(&self, code: &str, name: &str) -> String {
        let russian = || LANGUAGES_RU.iter().find(|(c, _)| *c == code);
        let found = std::ptr::eq(self, &raw const RU).then(russian).flatten();
        found.map_or(name, |(_, name)| name).to_owned()
    }
}

/// Puts `value` in place of `{}`.
pub fn fill(text: &str, value: &str) -> String {
    text.replacen("{}", value, 1)
}

const LANGUAGES_RU: &[(&str, &str)] = &[
    ("af", "Африкаанс"),
    ("ak", "Акан"),
    ("sq", "Албанский"),
    ("am", "Амхарский"),
    ("ar", "Арабский"),
    ("hy", "Армянский"),
    ("az", "Азербайджанский"),
    ("eu", "Баскский"),
    ("be", "Белорусский"),
    ("bn", "Бенгальский"),
    ("bg", "Болгарский"),
    ("my", "Бирманский"),
    ("ca", "Каталанский"),
    ("zh-Hans", "Китайский (упрощённый)"),
    ("zh-Hant", "Китайский (традиционный)"),
    ("hr", "Хорватский"),
    ("cs", "Чешский"),
    ("da", "Датский"),
    ("nl", "Нидерландский"),
    ("en", "Английский"),
    ("et", "Эстонский"),
    ("fil", "Филиппинский"),
    ("fi", "Финский"),
    ("fr", "Французский"),
    ("gl", "Галисийский"),
    ("ka", "Грузинский"),
    ("de", "Немецкий"),
    ("el", "Греческий"),
    ("gu", "Гуджарати"),
    ("ha", "Хауса"),
    ("he", "Иврит"),
    ("hi", "Хинди"),
    ("hu", "Венгерский"),
    ("is", "Исландский"),
    ("id", "Индонезийский"),
    ("it", "Итальянский"),
    ("ja", "Японский"),
    ("jv", "Яванский"),
    ("kn", "Каннада"),
    ("kk", "Казахский"),
    ("km", "Кхмерский"),
    ("rw", "Киньяруанда"),
    ("ko", "Корейский"),
    ("lo", "Лаосский"),
    ("lv", "Латышский"),
    ("lt", "Литовский"),
    ("mk", "Македонский"),
    ("ms", "Малайский"),
    ("ml", "Малаялам"),
    ("mr", "Маратхи"),
    ("mn", "Монгольский"),
    ("ne", "Непальский"),
    ("no", "Норвежский"),
    ("nb", "Норвежский (букмол)"),
    ("fa", "Персидский"),
    ("pl", "Польский"),
    ("pt-BR", "Португальский (Бразилия)"),
    ("pt-PT", "Португальский (Португалия)"),
    ("pa", "Панджаби"),
    ("ro", "Румынский"),
    ("ru", "Русский"),
    ("sr", "Сербский"),
    ("sd", "Синдхи"),
    ("si", "Сингальский"),
    ("sk", "Словацкий"),
    ("sl", "Словенский"),
    ("es", "Испанский"),
    ("su", "Сунданский"),
    ("sw", "Суахили"),
    ("sv", "Шведский"),
    ("ta", "Тамильский"),
    ("te", "Телугу"),
    ("th", "Тайский"),
    ("tr", "Турецкий"),
    ("uk", "Украинский"),
    ("ur", "Урду"),
    ("uz", "Узбекский"),
    ("vi", "Вьетнамский"),
    ("zu", "Зулу"),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    #[test]
    fn both_languages_have_every_text() {
        for key in KEYS {
            let [en, ru] = [&EN, &RU].map(|table| table.get(key).unwrap());
            assert!(!en.is_empty(), "{key}");
            let cyrillic = |c: char| ('а'..='я').contains(&c.to_ascii_lowercase()) || c == 'ё';
            assert!(ru.chars().any(cyrillic), "{key}: {ru}");
            assert!(!en.chars().any(cyrillic), "{key}: {en}");
            let gaps = |text: &str| text.matches("{}").count();
            assert_eq!(gaps(en), gaps(ru), "{key}");
        }
    }

    #[test]
    fn the_screens_ask_only_for_texts_that_exist() {
        let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut asked = BTreeSet::new();
        for file in std::fs::read_dir(ui).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            for part in text.split("T.t(\"").skip(1) {
                asked.insert(part.split('"').next().unwrap().to_owned());
            }
        }
        assert!(asked.contains("add_translation"));
        for key in asked {
            assert!(EN.get(&key).is_some(), "{key}");
        }
    }

    #[test]
    fn the_locale_chooses_the_language() {
        assert_eq!(Texts::of(Some("ru")).start, "Старт");
        for other in [Some("de"), None] {
            assert_eq!(Texts::of(other).start, "Start");
        }
        assert_eq!(
            Texts::of(Some("ru")).language_name("de", "German"),
            "Немецкий"
        );
        assert_eq!(Texts::of(None).language_name("de", "German"), "German");
    }
}
