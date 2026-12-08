use axum::body::Bytes;

use super::Output;
use super::wire::{BadFrame, Join, Packet, Reader};

const MAX_PER_SIDE: usize = 3;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Mode {
    Duel,
    Teams,
    Fight,
}

pub(super) struct Player {
    pub id: u64,
    pub client_id: i32,
    pub join: Join,
    pub output: Output,
    side: usize,
    input: [u8; 5],
}

impl Player {
    pub fn new(id: u64, client_id: i32, join: Join, output: Output) -> Self {
        Self {
            id,
            client_id,
            join,
            output,
            side: 0,
            input: [0; 5],
        }
    }
}

pub(super) struct Room {
    mode: Mode,
    players: Vec<Player>,
    teams: [i32; 2],
    pub started: bool,
    frame: i32,
}

impl Room {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            players: Vec::new(),
            teams: [0, 1],
            started: false,
            frame: 0,
        }
    }

    pub fn empty(&self) -> bool {
        self.players.is_empty()
    }

    pub fn open(&self) -> bool {
        let capacity = match self.mode {
            Mode::Duel => 2,
            Mode::Teams => MAX_PER_SIDE * 2,
            Mode::Fight => 4,
        };
        !self.started && self.players.len() < capacity
    }

    fn on_side(&self, side: usize) -> usize {
        self.players.iter().filter(|p| p.side == side).count()
    }

    fn send(&self, bytes: Bytes, except: Option<u64>) {
        for player in &self.players {
            if Some(player.id) != except {
                player.output.send(bytes.clone());
            }
        }
    }

    fn player_packet(&self, player: &Player, is_you: bool) -> Bytes {
        let packet = Packet::new(1);
        let packet = match self.mode {
            Mode::Duel => packet
                .int(player.side as i32)
                .equipment(&player.join, player.join.skin)
                .int(i32::from(is_you)),
            Mode::Teams | Mode::Fight => {
                let skin = if self.mode == Mode::Teams {
                    self.teams[player.side]
                } else {
                    player.join.skin
                };
                packet
                    .int(player.client_id)
                    .equipment(&player.join, skin)
                    .int(i32::from(is_you))
                    .int(player.side as i32)
            }
        };
        packet.string(&player.join.name).finish()
    }

    fn team_packet(&self, side: usize) -> Bytes {
        Packet::new(8)
            .int(-1000 - side as i32)
            .int(self.teams[side])
            .finish()
    }

    pub fn add(&mut self, mut player: Player) {
        if self.mode == Mode::Duel {
            player.side = self.players.len();
            self.players.push(player);
            if self.players.len() == 2 {
                self.start();
            }
            return;
        }

        player.side = usize::from(self.on_side(0) > self.on_side(1));
        let team = player.join.skin;
        if self.on_side(player.side) == 0
            && (0..=255).contains(&team)
            && team != self.teams[1 - player.side]
        {
            self.teams[player.side] = team;
        }
        let joining_id = player.id;
        player.output.send(self.player_packet(&player, true));
        for other in &self.players {
            player.output.send(self.player_packet(other, false));
        }
        for side in [0, 1] {
            player.output.send(self.team_packet(side));
        }
        let announced = self.player_packet(&player, false);
        self.players.push(player);
        self.send(announced, Some(joining_id));
        if let Some(host) = self.players.first() {
            host.output.send(Packet::new(9).finish());
        }
    }

    fn start(&mut self) {
        self.started = true;
        if self.mode != Mode::Duel {
            self.send(Packet::new(7).finish(), None);
        }
        for receiver in &self.players {
            for player in &self.players {
                receiver
                    .output
                    .send(self.player_packet(player, receiver.id == player.id));
            }
        }
    }

    pub fn receive(&mut self, id: u64, kind: i32, reader: &mut Reader<'_>) -> Result<(), BadFrame> {
        let Some(index) = self.players.iter().position(|player| player.id == id) else {
            return Ok(());
        };
        let player = &self.players[index];
        let side = player.side;
        match kind {
            0 => {
                let width = if self.mode == Mode::Duel { 4 } else { 5 };
                reader.read_inputs(&mut self.players[index].input[..width]);
            }
            6 if self.mode != Mode::Duel || self.started => {
                let text = reader.chat()?;
                if !text.is_empty() && (self.mode == Mode::Duel || text != "#KBPING#") {
                    self.send(
                        Packet::new(6)
                            .int(side as i32)
                            .string(&format!("{} : {text}", player.join.name))
                            .finish(),
                        None,
                    );
                }
            }
            2 if self.mode != Mode::Duel && !self.started => {
                let target = usize::from(reader.int()? == 1);
                let moved = target != side && self.on_side(target) < MAX_PER_SIDE;
                let client = player.client_id;
                if moved {
                    self.players[index].side = target;
                    self.send(
                        Packet::new(2).int(client).int(target as i32).finish(),
                        Some(id),
                    );
                } else {
                    player
                        .output
                        .send(Packet::new(2).int(client).int(side as i32).finish());
                }
            }
            8 if self.mode != Mode::Duel && !self.started => {
                let team = reader.int()?;
                if !(0..=255).contains(&team) || team == self.teams[1 - side] {
                    player.output.send(self.team_packet(side));
                } else {
                    self.teams[side] = team;
                    self.send(
                        Packet::new(8).int(player.client_id).int(team).finish(),
                        Some(id),
                    );
                }
            }
            7 if self.mode != Mode::Duel
                && !self.started
                && index == 0
                && self.players.len() >= 2 =>
            {
                self.start();
            }
            _ => {}
        }
        Ok(())
    }

    pub fn tick(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        let mut packet = Packet::new(0).int(self.frame);
        if self.mode == Mode::Duel {
            for side in [0, 1] {
                let input = self
                    .players
                    .iter()
                    .find(|player| player.side == side)
                    .map_or(&[0; 4][..], |player| &player.input[..4]);
                packet = packet.bytes(input);
            }
        } else {
            packet = packet.int(self.players.len() as i32);
            for player in &self.players {
                packet = packet.int(player.client_id).bytes(&player.input);
            }
        }
        self.send(packet.finish(), None);
    }

    pub fn remove(&mut self, id: u64) {
        let Some(index) = self.players.iter().position(|player| player.id == id) else {
            return;
        };
        let removed = self.players.remove(index);
        if self.mode != Mode::Duel {
            self.send(Packet::new(3).int(removed.client_id).finish(), None);
            if index == 0
                && !self.started
                && let Some(host) = self.players.first()
            {
                host.output.send(Packet::new(9).finish());
            }
        }
    }
}
