# What a 1v1.lol match sends

This covers both builds the server hosts: 3.800 first, then 4.46 (below),
which numbers its RPCs differently. Rooms carry their build
(`nameserver.js` `buildOf`), and the referee reads each with its own list.

## Build 3.800

Recorded with two headless players on this server (`MP_DEBUG=1`, RPC arguments
logged in full), one firing at the other until it died. The RPC names come
from the build's `PhotonServerSettings` RPC list (PUN sends the index, as
event 200 parameter 5) and the method signatures from its IL2CPP metadata.

## Room properties (SetProperties by the master client)

| Property                             | When                                                           |
| ------------------------------------ | -------------------------------------------------------------- |
| `curScn`                             | scene: `MainMenu`, then the map (`NormalMap`)                  |
| `gameStarted: true`, `gameStartTime` | the match starts                                               |
| `gameOver: true`                     | the match is over; sent again every second until players leave |

The master client is a player, so these are claims, not facts.

## RPCs that matter (event 200)

| Index | RPC                        | Sent by                                                                         | Arguments                                                           |
| ----- | -------------------------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| 7     | `PlayerController.TakeHit` | the shooter, on the victim's player view (`viewID / 1000` = the victim's actor) | `[weaponType, damagerPos (Vector3), shotsCounter, headShotCounter]` |
| 24    | `GameManager.PlayerDied`   | **the player who died**, on scene view 1                                        | `[deadActorNr, killerActorNr]`                                      |
| 32    | `ChangeSkinsRPC`           | each player at spawn                                                            |                                                                     |

Others seen in a match: 17 `ShotOccured`, 15 `FinishedAiming`, 19
`StartedReload`, 20 `CancelReloadAnimation`, 34 `CreateBuildingRemote`, 35
`DestroyBuildingRemote`, 36 `HitBuildingRemote`, 16 `ChangeStateRemote`.

The full list, by index: 0 ActivateBuilding, 1 BuildingStatusUpdate, 2
ClickRpc, 3 DestroyRpc, 4 DestroySpaceship, 5 Fire, 6 RespawnSpaceship, 7
TakeHit, 8 ShapeStateChanged, 9 ChangeDoorRotation, 10 Shoot, 11 SwitchWeapon,
12 UnequipWeapon, 13 StartedZooming, 14 StartedAiming, 15 FinishedAiming, 16
ChangeStateRemote, 17 ShotOccured, 18 CancelReloadRemote, 19 StartedReload, 20
CancelReloadAnimation, 21 PlayerReady, 22 UpdateUsersList, 23 PlayerKilled, 24
PlayerDied, 25 ShowDamage, 26 StartHit, 27 UpdateCrouch, 28 FinishHit, 29
HittedSomething, 30 ChangeColorRPC, 31 KickPlayer, 32 ChangeSkinsRPC, 33
HitAir, 34 CreateBuildingRemote, 35 DestroyBuildingRemote, 36
HitBuildingRemote, 37 ShapeStateChangedRemote, 38 BuildingShapeChangedRemote,
39 ExecuteGenericRemote, 40 ChangeWeaponSkinsRPC, 41 Emote, 42
PartyStartGameMultiplayer, 43 PartyStartGamePrivate, 44 UpdatePartyMembersUI,
45 KillAllBuildingsRemote, 46 PlayEmoteInGame, 47 StopEmoteInGame, 48
UpdateAllPartyUI.

## How a 1v1 ends

1v1 is one life each. In the recording the shooter (actor 1) sent seven
`TakeHit` on actor 2's player; actor 2's own client then sent
`PlayerDied [2, 1]`, and within a second the master client set `gameOver`.
With nobody dead, the round runs out after three minutes ("Time's Up!") and
nobody wins.

So the result is read like this (`games/1v1/referee.js`):

- the dead player's own `PlayerDied` naming itself as dead is its loss (one
  player cannot make another's client say it died);
- the killer is credited with the kill only if it hit the dead player's view
  in the 15 s before, and a hit counts only if the shooter sent `ShotOccured`
  in the 2 s before it;
- more than 15 hits a second from one shooter voids the match;
- `gameOver` with nobody dead counts as a draw only once most of the
  3-minute round has run (170 s); earlier, a client ended it and the match
  counts for nobody.

A player who leaves before `gameOver` has left a match in progress.

In competitive modes the game also sets a room property
`USERID_<Photon user id>` to the 55GMS account uuid for each player, and its
ranked search filter is `<rating> >= C1 AND <rating> <= C2` with the room's
range in `C1`/`C2` (see `master.js`: the server does not use it).

## Modes

| Mode                                                                                                            | Readable                                                                                                     | Winner                                                                                                                                                  |
| --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `1v1`                                                                                                           | yes, recorded                                                                                                | the player not named dead in a `PlayerDied` from the dead player's own stream, backed by that player's `TakeHit`s from the killer; time out = no winner |
| `1v1_Competitive` | yes: a live ranked match started the same way (`gameStarted`, the same spawn RPCs); its kill path was checked by replaying the recorded `1v1` messages through the referee | as `1v1` |
| `Teams_2v2_Competitive`, `BoxFight_Teams_2v2`, `Teams_City_ZoneWars`, `PipeRun_Race`, custom and practice modes | not recorded (four headless players are too slow on this machine); rounds, respawns and team scoring unknown | treated as unreadable: no XP, stats, rating or battle pass progress, and `Teams_2v2_Competitive` is left out of the competitive list                    |

## Build 4.46

Recorded on this server with two headless players (`MP_DEBUG_RPC=1` logs
every RPC with its arguments): three `1v1_Competitive` matches, two ended by a
kill after the shooter fired an assault rifle at the other; in one the victim
placed two walls first and the shooter broke them. The RPC names come from
4.46's `PhotonServerSettings` RPC list; the argument meanings from those
recordings (the IL2CPP names are obfuscated).

4.46 logs in to the name server with AppVersion `0.287_2.42` (its Photon Chat
with `0.287`); the master and game servers get only the token, which carries
the build (`nameserver.js`).

### Room properties

As 3.800, plus: `gameStarted: true` comes with `gameStartTime` and
`gameStartTimestamp`; `gameOver: true` comes with `hasTimedOut`, `isTie` and
`gameWinners` (the master client's claims). In ranked modes each player sets
`USERID_<Photon user id>` to its 55GMS uuid, and the creator widens `C1`/`C2`
while it waits, as in 3.800.

### RPCs that matter (event 200)

| Index | RPC                    | Sent by                                                      | Arguments                                                                  |
| ----- | ---------------------- | ------------------------------------------------------------ | -------------------------------------------------------------------------- |
| 28    | `TakeHit`              | the shooter, on the victim's player view (`viewID / 1000`)   | `[shooterActor, weaponId, 1, hitPos (Vector3), 1, headshot 0/1]`            |
| 21    | `PlayerDiedRemote`     | **the player who died**, on scene view 1                     | `[deadActorNr, killerActorNr, weaponId, bool]`                             |
| 11    | `FireWeaponRemote`     | the shooter, on its own view, once per shot                  | `[aimPos (Vector3), bool, 1]`                                              |
| 6     | `CreateBuildingRemote` | the builder, on scene view 1                                 | `[shape, pos, rotation, buildingId, actorNr, material, 1, time]`           |
| 12    | `HitBuildingRemote`    | the shooter, on scene view 1                                 | `[buildingId, damage, bool, bool, 1]`                                      |
| 7     | `DestroyBuildingRemote`| the client that broke it                                     | `[buildingId]`                                                             |
| 4     | `ChangeSkinsRPC`       | each player at spawn                                         | `[skinId]`                                                                 |

Others seen: 5 `ChangeStateRemote`, 27 `SwitchWeaponRemote [weaponId, slot]`,
29 `ToggleAimingRemote`, 30 `ToggleReloadRemote`.

The full list, by index: 0 ActivateBuilding, 1 BuildingShapeChangedRemote, 2
BuildingStatusUpdate, 3 ChangeColorRPC, 4 ChangeSkinsRPC, 5
ChangeStateRemote, 6 CreateBuildingRemote, 7 DestroyBuildingRemote, 8
DestroyRpc, 9 Emote, 10 ExecuteGenericRemote, 11 FireWeaponRemote, 12
HitBuildingRemote, 13 KickPlayer, 14 KillAllBuildingsRemote, 15
OnDroppingBall, 16 OnHitRemote, 17 OnPlayerCapturedBall, 18
PartyStartGameMultiplayer, 19 PartyStartGamePrivate, 20 PlayEmoteInGame, 21
PlayerDiedRemote, 22 PlayerLeftBoundaries, 23 RespawnBall, 24 ShowDamage, 25
StopEmoteInGame, 26 StopFlashingBall, 27 SwitchWeaponRemote, 28 TakeHit, 29
ToggleAimingRemote, 30 ToggleReloadRemote, 31 UpdateAllPartyUI, 32
UpdatePartyMembersUI, 33 UpdateScore, 34 CallNextWaveRemote, 35
ZombieSpawnedRemote, 36 ForceLostRpc, 37 ForceTieRpc, 38 ForceWinRpc, 39
SetBuildingInfinityHealthRpc, 40 SetBuildingsInfinityHealthRpc, 41
PickUpRemote, 42 DropWeaponRemote, 43 HealPlayer, 44 RemoveWeaponRemote, 45
TakeRestorativeHit, 46 ToggleChannelRemote, 47 TriggerChannelAnimation, 48
OpenCrateRemote, 49 SetRemoteValues, 50 SwapWeaponRemote, 51 PlayerDown, 52
ChannelReviveRemote, 53 ToggleRevivingAnimation, 54 PlayerRevivedRemote, 55
SetTargetPlayerRemote, 56 TrySetNextNodePathRemote, 57 SetStateRemote, 58
ClickRpc, 59 SpawnExplosionRPC, 60 SwapWeaponSlotsRPC, 61
HitDestructiblePropRPC.

### How a 4.46 1v1 ends

As 3.800: the shooter's `TakeHit`s on the victim, then the victim's own
`PlayerDiedRemote [victim, shooter, …]`, then the master client's `gameOver`
within half a second. The referee (`games/1v1/referee.js`) reads it with the
same rules, using `FireWeaponRemote` as the shot that must come before a hit.
Run against the third recording, it decided the match for the shooter and
55GMS applied it (rating ±11).

### Challenge counters

The result posted to 55GMS gives each player `counters`:
`Build` (`CreateBuildingRemote` from that player) and `SpendSecondsInMatch`
(from `gameStarted` to the end, or to when the player left). 55GMS counts
matches, wins and kills itself from the result. A player's `TakeHit` carries
no damage amount, so damage dealt is not counted.

### Modes

| Mode              | Readable                                    |
| ----------------- | ------------------------------------------- |
| `1v1_Competitive` | yes, recorded                               |
| others (casual `1v1`, `1v1_Clash`, …) | not recorded: treated as unreadable, as in 3.800 |

