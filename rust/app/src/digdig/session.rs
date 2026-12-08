use tokio::sync::{mpsc, watch};

use super::accounts::{Account, AccountUpdate, Accounts, Verification};
use super::achievements::{Achievements, achievement_id};
use super::cipher::{ClientCipher, ServerCipher};
use super::stream::{
    ClientMessage, mask_stream, read_client_messages, read_varint, unmask_client, varint,
    write_varint,
};
use super::view::View;
use super::world::Digger;

pub const MSG_SQUAD: u32 = 18;
pub const MSG_SQUAD_JOINED: u32 = 27;
const MSG_SIGN_OUT: u32 = 6;
const MSG_SQUADS_READY: u32 = 26;
const MSG_ACHIEVEMENT: u32 = 22;

const FACES: &[&str] = &[
    "8ball",
    "allseeing",
    "creepy",
    "cute",
    "cyclops",
    "dizzy",
    "faceless",
    "florrio",
    "intellectual",
    "kirk",
    "kirkier",
    "moyai",
    "pixels",
    "sarcastic",
    "spider",
    "toocool",
];
const SPINNERS: &[&str] = &[
    "blob",
    "fast",
    "gear",
    "landmine",
    "naked",
    "omniring",
    "smasher",
    "spike",
    "tentacles",
    "tracker",
    "wobbly",
    "wrong_way",
];

pub fn random_bot_skins() -> [u8; 2] {
    let face = if rand::random::<f64>() < 0.4 {
        let index = rand::random_range(1..FACES.len()) as u8;
        if index >= 15 { index + 1 } else { index }
    } else {
        0
    };
    let spinner = if rand::random::<f64>() < 0.3 {
        rand::random_range(1..=SPINNERS.len()) as u8
    } else {
        0
    };
    [face, spinner]
}

pub enum Job {
    SignIn(String),
    Buy { uuid: String, item: String },
}

pub enum JobResult {
    SignIn(Verification),
    Buy(Result<Account, String>),
}

impl Job {
    pub async fn run(self, accounts: &Accounts) -> JobResult {
        match self {
            Self::SignIn(token) => JobResult::SignIn(accounts.verify_token(&token).await),
            Self::Buy { uuid, item } => JobResult::Buy(accounts.buy_skin(&uuid, &item).await),
        }
    }
}

pub struct Client {
    pub lobby: u64,
    pub started: bool,
    pub wants_play: bool,
    pub nickname: String,
    pub squad: Option<u32>,
    pub digger: Option<u32>,
    pub dead: Option<(Digger, u64)>,
    pub view: View,
    pub achievements: Achievements,
    pub account: Option<Account>,
    pub skins: [u8; 2],
    pub ack: u32,
    wanted_skins: [u8; 2],
    buying: bool,
    out_seq: u32,
    rx: ClientCipher,
    tx: ServerCipher,
    outgoing: mpsc::Sender<Vec<u8>>,
    stopped: watch::Sender<bool>,
    updates: mpsc::UnboundedSender<AccountUpdate>,
}

impl Client {
    pub fn new(
        lobby: u64,
        outgoing: mpsc::Sender<Vec<u8>>,
        stopped: watch::Sender<bool>,
        updates: mpsc::UnboundedSender<AccountUpdate>,
    ) -> Self {
        Self {
            lobby,
            outgoing,
            stopped,
            updates,
            started: false,
            wants_play: false,
            nickname: String::new(),
            squad: None,
            digger: None,
            dead: None,
            view: View::default(),
            achievements: Achievements::default(),
            account: None,
            skins: [0, 0],
            ack: 0,
            wanted_skins: [0, 0],
            buying: false,
            out_seq: 0,
            rx: ClientCipher::default(),
            tx: ServerCipher::default(),
        }
    }

    pub fn send(&mut self, kind: u8, body: &[u8]) {
        if *self.stopped.borrow() {
            return;
        }
        if self.outgoing.try_send(self.tx.seal(kind, body)).is_err() {
            self.stopped.send_replace(true);
        }
    }

    pub fn send_messages(&mut self, messages: impl IntoIterator<Item = (u32, Vec<u8>)>) {
        let mut body = vec![1];
        for (kind, data) in messages {
            self.out_seq = self.out_seq.wrapping_add(1);
            write_varint(&mut body, self.out_seq);
            write_varint(&mut body, kind);
            body.extend(data);
        }
        if body.len() > 1 {
            mask_stream(&mut body[1..]);
            self.send(5, &body);
        }
    }

    pub fn receive(&mut self, data: &[u8]) -> Vec<ClientMessage> {
        let Some(packet) = self.rx.open(data) else {
            return Vec::new();
        };
        match packet.kind {
            48 => {
                self.started = true;
                self.send_messages([(MSG_SQUADS_READY, Vec::new())]);
                Vec::new()
            }
            1 => {
                let body = unmask_client(&packet.body);
                let (_, start) = read_varint(&body, 0);
                read_client_messages(&body, start)
            }
            _ => Vec::new(),
        }
    }

    pub fn buy(&mut self, item: &str) -> Option<Job> {
        let account = self.account.as_ref()?;
        let sold = SPINNERS.contains(&item) || item != "spider" && FACES.contains(&item);
        if self.buying || !sold || account.items.iter().any(|owned| owned == item) {
            return None;
        }
        self.buying = true;
        Some(Job::Buy {
            uuid: account.uuid.clone(),
            item: item.to_owned(),
        })
    }

    pub fn result(&mut self, result: JobResult) {
        match result {
            JobResult::SignIn(Verification::Unavailable) => return,
            JobResult::SignIn(Verification::Invalid) => {
                self.account = None;
                self.send_messages([(MSG_SIGN_OUT, Vec::new())]);
            }
            JobResult::SignIn(Verification::Account(account)) => {
                self.achievements.load(Some(&account));
                self.account = Some(account);
            }
            JobResult::Buy(result) => {
                self.buying = false;
                if let Ok(account) = result
                    && self
                        .account
                        .as_ref()
                        .is_some_and(|current| current.uuid == account.uuid)
                {
                    self.account = Some(account);
                }
            }
        }
        self.refresh_skins();
    }

    pub fn account_update(&mut self, update: AccountUpdate) {
        let Some(current) = &mut self.account else {
            return;
        };
        match update {
            AccountUpdate::Gold { uuid, gold } if uuid == current.uuid => current.gold = gold,
            AccountUpdate::Stats { uuid, stats } if uuid == current.uuid => {
                self.achievements.set_totals(stats)
            }
            AccountUpdate::Achievement(account) if account.uuid == current.uuid => {
                current.gold = account.gold;
                current.achievements = account.achievements;
                current.items = account.items;
                self.refresh_skins();
            }
            _ => {}
        }
    }

    pub fn equip(&mut self, face: u8, spinner: u8) {
        self.wanted_skins = [face, spinner];
        self.refresh_skins();
    }

    fn refresh_skins(&mut self) {
        for (slot, catalog) in [FACES, SPINNERS].into_iter().enumerate() {
            let index = self.wanted_skins[slot];
            let owned = index
                .checked_sub(1)
                .and_then(|index| catalog.get(usize::from(index)))
                .is_some_and(|name| {
                    self.account
                        .as_ref()
                        .is_some_and(|account| account.items.iter().any(|item| item == name))
                });
            self.skins[slot] = if owned { index } else { 0 };
        }
    }

    pub fn unlock(&mut self, indexes: Vec<u8>, accounts: &Accounts) {
        self.send_messages(
            indexes
                .iter()
                .map(|&index| (MSG_ACHIEVEMENT, varint(u32::from(index)))),
        );
        if let Some(account) = &self.account {
            for id in indexes.into_iter().filter_map(achievement_id) {
                accounts.unlock_achievement(&account.uuid, id, &self.updates);
            }
        }
    }

    pub fn end_life(&mut self, digger: &Digger, accounts: &Accounts, run: &str) {
        if let Some(account) = &self.account {
            accounts.grant_gold(
                &account.uuid,
                digger.gold + digger.bonus_gold,
                &format!("digdig:{run}:{}", digger.id),
                &self.updates,
            );
        }
        let (indexes, life) = self.achievements.end_life(digger);
        self.unlock(indexes, accounts);
        if let (Some(account), Some(life)) = (&self.account, life) {
            accounts.add_stats(
                &account.uuid,
                &life,
                &format!("digdig-stats:{run}:{}", digger.id),
                &self.updates,
            );
        }
    }
}
