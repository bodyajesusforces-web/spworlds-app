#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::fs;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

const API_BASE: &str = "https://spworlds.ru/api/public";
const CONFIG_FILE: &str = "config.json";

#[derive(Serialize, Deserialize, Default, Clone)]
struct Config {
    card_id: String,
    card_token: String,
}

#[derive(Deserialize, Debug, Clone)]
struct CardInfo {
    balance: i64,
    webhook: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct AccountMe {
    username: String,
    #[serde(rename = "minecraftUUID")]
    minecraft_uuid: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
struct PlayerCard {
    name: String,
    number: String,
}

#[derive(Deserialize, Debug, Clone)]
struct DiscordUser {
    username: String,
}

#[derive(Deserialize, Debug)]
struct TransactionResponse {
    balance: i64,
}

enum ApiResult {
    Card(Result<CardInfo, String>),
    Profile(Result<AccountMe, String>),
    Transfer(Result<i64, String>),
    PlayerCards(Result<Vec<PlayerCard>, String>),
    DiscordLookup(Result<String, String>),
}

#[derive(PartialEq)]
enum Tab {
    Dashboard,
    Transfer,
    Search,
    Settings,
}

struct SpWorldsApp {
    config: Config,
    active_tab: Tab,
    status: String,
    loading: bool,

    // Данные
    card_info: Option<CardInfo>,
    profile: Option<AccountMe>,

    // Поля перевода
    receiver: String,
    amount: String,
    comment: String,

    // Поля поиска
    search_nick: String,
    found_cards: Vec<PlayerCard>,
    search_discord: String,
    found_discord_nick: Option<String>,

    // Канал для фоновых запросов
    tx: Sender<ApiResult>,
    rx: Receiver<ApiResult>,
}

impl SpWorldsApp {
    fn new() -> Self {
        let config: Config = fs::read_to_string(CONFIG_FILE)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let active_tab = if config.card_id.is_empty() || config.card_token.is_empty() {
            Tab::Settings
        } else {
            Tab::Dashboard
        };

        let (tx, rx) = mpsc::channel();

        let mut app = Self {
            config,
            active_tab,
            status: String::new(),
            loading: false,
            card_info: None,
            profile: None,
            receiver: String::new(),
            amount: String::new(),
            comment: String::new(),
            search_nick: String::new(),
            found_cards: Vec::new(),
            search_discord: String::new(),
            found_discord_nick: None,
            tx,
            rx,
        };

        if app.active_tab == Tab::Dashboard {
            app.fetch_dashboard();
        }

        app
    }

    fn auth_header(&self) -> String {
        let raw = format!("{}:{}", self.config.card_id.trim(), self.config.card_token.trim());
        format!("Bearer {}", STANDARD.encode(raw))
    }

    fn save_config(&mut self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.config) {
            let _ = fs::write(CONFIG_FILE, json);
            self.status = "Настройки сохранены".into();
        }
    }

    fn fetch_dashboard(&mut self) {
        self.loading = true;
        self.status = "Загрузка данных...".into();
        let auth = self.auth_header();

        let tx_card = self.tx.clone();
        let auth_card = auth.clone();
        thread::spawn(move || {
            let res = ureq::get(&format!("{API_BASE}/card"))
                .set("Authorization", &auth_card)
                .call()
                .map_err(|e| format!("Ошибка API: {e}"))
                .and_then(|r| r.into_json::<CardInfo>().map_err(|e| e.to_string()));
            let _ = tx_card.send(ApiResult::Card(res));
        });

        let tx_me = self.tx.clone();
        thread::spawn(move || {
            let res = ureq::get(&format!("{API_BASE}/accounts/me"))
                .set("Authorization", &auth)
                .call()
                .map_err(|e| format!("Ошибка профиля: {e}"))
                .and_then(|r| r.into_json::<AccountMe>().map_err(|e| e.to_string()));
            let _ = tx_me.send(ApiResult::Profile(res));
        });
    }

    fn send_transfer(&mut self) {
        let Ok(amount_num) = self.amount.trim().parse::<i64>() else {
            self.status = "Укажи корректную сумму (целое число)".into();
            return;
        };
        if self.receiver.trim().is_empty() || amount_num <= 0 {
            self.status = "Заполни номер карты и сумму больше 0".into();
            return;
        }

        self.loading = true;
        self.status = "Отправка перевода...".into();
        let auth = self.auth_header();
        let receiver = self.receiver.trim().to_string();
        let comment = self.comment.trim().to_string();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let body = serde_json::json!({
                "receiver": receiver,
                "amount": amount_num,
                "comment": comment
            });
            let res = ureq::post(&format!("{API_BASE}/transactions"))
                .set("Authorization", &auth)
                .send_json(body)
                .map_err(|e| format!("Ошибка перевода: {e}"))
                .and_then(|r| r.into_json::<TransactionResponse>().map_err(|e| e.to_string()))
                .map(|tr| tr.balance);
            let _ = tx.send(ApiResult::Transfer(res));
        });
    }

    fn lookup_player_cards(&mut self) {
        if self.search_nick.trim().is_empty() {
            return;
        }
        self.loading = true;
        self.status = "Поиск карт игрока...".into();
        let auth = self.auth_header();
        let nick = self.search_nick.trim().to_string();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let res = ureq::get(&format!("{API_BASE}/accounts/{nick}/cards"))
                .set("Authorization", &auth)
                .call()
                .map_err(|e| format!("Игрок не найден: {e}"))
                .and_then(|r| r.into_json::<Vec<PlayerCard>>().map_err(|e| e.to_string()));
            let _ = tx.send(ApiResult::PlayerCards(res));
        });
    }

    fn lookup_discord(&mut self) {
        if self.search_discord.trim().is_empty() {
            return;
        }
        self.loading = true;
        self.status = "Поиск по Discord ID...".into();
        let auth = self.auth_header();
        let did = self.search_discord.trim().to_string();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let res = ureq::get(&format!("{API_BASE}/users/{did}"))
                .set("Authorization", &auth)
                .call()
                .map_err(|e| format!("Пользователь не найден: {e}"))
                .and_then(|r| r.into_json::<DiscordUser>().map_err(|e| e.to_string()))
                .map(|u| u.username);
            let _ = tx.send(ApiResult::DiscordLookup(res));
        });
    }

    fn process_responses(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.loading = false;
            match msg {
                ApiResult::Card(Ok(info)) => {
                    self.card_info = Some(info);
                    self.status = "Данные обновлены".into();
                }
                ApiResult::Card(Err(e)) => self.status = e,
                ApiResult::Profile(Ok(me)) => self.profile = Some(me),
                ApiResult::Profile(Err(_)) => {}
                ApiResult::Transfer(Ok(new_balance)) => {
                    if let Some(card) = &mut self.card_info {
                        card.balance = new_balance;
                    }
                    self.status = format!("Перевод выполнен! Новый баланс: {new_balance} АР");
                    self.amount.clear();
                    self.comment.clear();
                }
                ApiResult::Transfer(Err(e)) => self.status = e,
                ApiResult::PlayerCards(Ok(cards)) => {
                    self.found_cards = cards;
                    self.status = "Карты загружены".into();
                }
                ApiResult::PlayerCards(Err(e)) => {
                    self.found_cards.clear();
                    self.status = e;
                }
                ApiResult::DiscordLookup(Ok(nick)) => {
                    self.found_discord_nick = Some(nick);
                    self.status = "Игрок найден".into();
                }
                ApiResult::DiscordLookup(Err(e)) => {
                    self.found_discord_nick = None;
                    self.status = e;
                }
            }
        }
    }
}

impl eframe::App for SpWorldsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_responses();

        egui::TopBottomPanel::top("nav").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.active_tab, Tab::Dashboard, "Главная");
                ui.selectable_value(&mut self.active_tab, Tab::Transfer, "Перевод");
                ui.selectable_value(&mut self.active_tab, Tab::Search, "Поиск");
                ui.selectable_value(&mut self.active_tab, Tab::Settings, "Настройки");
            });
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if self.loading {
                    ui.spinner();
                }
                ui.label(&self.status);
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            match self.active_tab {
                Tab::Dashboard => {
                    ui.heading("SPWorlds Кошелёк");
                    ui.add_space(8.0);
                    if let Some(me) = &self.profile {
                        ui.label(format!("Игрок: {}", me.username));
                    }
                    if let Some(card) = &self.card_info {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("{} АР", card.balance))
                                .size(32.0)
                                .strong(),
                        );
                        if let Some(wh) = &card.webhook {
                            ui.label(format!("Webhook: {wh}"));
                        }
                    } else {
                        ui.label("Нет данных. Проверь ID и токен карты в Настройках.");
                    }
                    ui.add_space(12.0);
                    if ui.button("Обновить баланс").clicked() {
                        self.fetch_dashboard();
                    }
                }
                Tab::Transfer => {
                    ui.heading("Перевод АРов");
                    ui.add_space(8.0);
                    ui.label("Номер карты получателя (5 цифр):");
                    ui.text_edit_singleline(&mut self.receiver);
                    ui.add_space(4.0);
                    ui.label("Сумма (АР):");
                    ui.text_edit_singleline(&mut self.amount);
                    ui.add_space(4.0);
                    ui.label("Комментарий:");
                    ui.text_edit_singleline(&mut self.comment);
                    ui.add_space(10.0);
                    if ui.button("Отправить перевод").clicked() {
                        self.send_transfer();
                    }
                }
                Tab::Search => {
                    ui.heading("Поиск по SPWorlds");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label("Ник игрока:");
                        ui.text_edit_singleline(&mut self.search_nick);
                        if ui.button("Найти карты").clicked() {
                            self.lookup_player_cards();
                        }
                    });
                    for c in &self.found_cards {
                        ui.horizontal(|ui| {
                            ui.label(format!("• {} — {}", c.name, c.number));
                            if ui.small_button("Перевести").clicked() {
                                self.receiver = c.number.clone();
                                self.active_tab = Tab::Transfer;
                            }
                        });
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Discord ID:");
                        ui.text_edit_singleline(&mut self.search_discord);
                        if ui.button("Узнать ник").clicked() {
                            self.lookup_discord();
                        }
                    });
                    if let Some(nick) = &self.found_discord_nick {
                        ui.label(format!("Ник в Minecraft: {nick}"));
                    }
                }
                Tab::Settings => {
                    ui.heading("Авторизация карты");
                    ui.add_space(8.0);
                    ui.label("ID карты (из настроек карты на spworlds.ru):");
                    ui.text_edit_singleline(&mut self.config.card_id);
                    ui.add_space(4.0);
                    ui.label("Токен карты:");
                    ui.add(egui::TextEdit::singleline(&mut self.config.card_token).password(true));
                    ui.add_space(10.0);
                    if ui.button("Сохранить и подключиться").clicked() {
                        self.save_config();
                        self.active_tab = Tab::Dashboard;
                        self.fetch_dashboard();
                    }
                }
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([420.0, 340.0])
            .with_min_inner_size([360.0, 280.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SPWorlds Desktop",
        options,
        Box::new(|_cc| Ok(Box::new(SpWorldsApp::new()))),
    )
}

