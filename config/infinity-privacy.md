# Infinity privacy policy

This policy is for your **Infinity account** and the **official game servers** that use it ("Infinity Official"). They are run as a hobby by the maintainer of the mods that use Infinity, not by any game's publisher. A server someone else hosts is run by that person, and their own rules apply, even if it lets you play with your Infinity account. Last updated: 23 December 2026.

## Who can use it

Only people **18 or older**. The mod asks you to confirm it before it registers a gamertag, signs in or plays. If you're under 18, please don't use Infinity.

To play on the official servers you also need a **Discord account** that is at least 7 days old, has a verified email address, and is a member of the Infinity Discord server (having accepted its rules). Signing in with Discord makes you a member once you accept the rules.

## One account for several games

Your gamertag, what signs it in (its PIN, and a key for each device you signed in with Discord) and your friends are kept in one place, Infinity, and work in every game that uses it. Infinity started empty: accounts made on an official server before Infinity were not copied here. If the mod has the gamertag and PIN of such an account saved on your computer, it registers them here for you the first time it uses Infinity, unless someone else has taken the name. Friends, friend requests and reports don't come along.

## Your Discord account

The simplest way in is **Sign in with Discord** in the mod. It opens Infinity's page in your browser (or on your phone, with the code the mod shows), where you log in at Discord and let Infinity see your account's basic details and add you to the Infinity Discord server. Discord then tells Infinity your Discord account's **id**, **username**, **display name** and **avatar**, and gives it a key to act for you. Infinity shows them on a confirmation page with the Discord server's rules. When you tick each rule and confirm, it adds you to the Infinity Discord server with the role its rules give, and records which version of the rules you agreed to and when. It uses Discord's key only for that, and doesn't keep it. A new player then picks a gamertag (the mod suggests the Discord username): it is tied to your Discord account, and the mod saves its PIN on your computer. If your Discord account already has a gamertag, the mod gets a **device key** instead: a key for that computer alone, beside your PIN. The Infinity Launcher keeps that key to itself and gives the games on the computer a **play key**, which can play but can't change your account. Your username and display name are only shown during the sign-in, and are not kept.

You can also tie your gamertag to your Discord account in the Infinity Discord server, with the bot's `/link` command and your gamertag's PIN. Only you see the command, your PIN and the answer. The bot passes your Discord account's **id**, the gamertag and the PIN to Infinity, which checks the PIN; the bot doesn't keep the PIN. Once the gamertag is tied, the bot welcomes you in the server's #welcome channel with a picture of your Discord avatar, your Discord username and the gamertag, which the server's members can see; it reads the avatar and username only to draw that picture and keeps neither.

You can also make a gamertag in the Infinity Discord server, in **#my-account**: the bot passes your Discord account's **id** and the gamertag you chose to Infinity, which makes it, ties it to your Discord account and gives you its PIN, shown only to you; the bot doesn't keep the PIN. In #my-account you can also see your gamertag, rename it, get a new PIN, see which devices are signed in and sign them out, or delete your account.

Infinity keeps your Discord account's **id**, tied to your gamertag: one gamertag per Discord account. When you leave the Infinity Discord server, are banned from it, or lose the role its rules give, the bot tells Infinity, which unties the gamertag; you can also untie it with `/unlink`. A gamertag that stays untied is deleted as an account is (see "How long it's kept"). Infinity also keeps your Discord **avatar**: a short code that points to Discord's own copy of the picture, so your friends' lists and the Infinity portal (see "Who sees what") can show it. It never gets your email address, and it contacts Discord only during a Discord sign-in.

## What Infinity keeps

In its database:

- your **gamertag** and a **hash of your PIN** (Argon2id; the PIN itself is never stored);
- your **Discord account's id** and its **avatar** code, once your gamertag is tied to it;
- for each device you signed in with Discord: a **hash of its key** (never the key itself), the device's name the mod sends (such as "Windows PC" or "Steam Deck"), and when it was made and last used. At most 32 per gamertag: one more replaces the one unused the longest;
- for each **play key**: a **hash of it**, the game it's for (or that it's for every game), the device that asked for it, and when it was made and last used. It stops working when that device is signed out, or, if it was asked for with your PIN, when the PIN changes;
- **which version of the Discord server's rules you agreed to** on the Discord sign-in page, and when;
- an **account number**: a random number made for your account. It stays the same for the account's whole life, also after a rename or a delete, and no other account ever gets it;
- the **gamertags your account had before**, with when and why each was given up (renamed, deleted, unused, untied). You can rename your gamertag once every **60 days**, in #my-account;
- when you registered and when you last signed in;
- **which version of this policy you accepted and when**;
- your **friends and friend requests**;
- any **voice-chat or camera report** you file: who you reported, the reason, what you wrote, when, and the host's note once it's reviewed;
- **bans**: the banned gamertag, the reason and when, its Discord account's id (so that account can't tie another gamertag), and sometimes the IP address it played from.

We don't ask for your email address, real name, age or any payment details, and there are no ads, trackers or analytics.

## What game servers get

When you play on a server that uses Infinity, official or not, the mod gives it a pass for that server only, which says your **gamertag**, your **account number** and the game it's for. The pass lasts a few minutes and also lets that server read your **friends' gamertags**, so the game can show them, and ask which of the players on it are your friends. Your friends' **account numbers** go only to official servers that need them. The mod never gives a game server your PIN or a key.

The one exception: versions of a mod from before Infinity send your gamertag and PIN to the official game server, which passes them to Infinity and doesn't keep them.

A game server may keep its own data about you, such as progress or things you made, under your account number. The official servers keep only their own bans, the old accounts from before Infinity described under "How long it's kept", and, for a game with ranked races, each player's **rating** (VR): the number, how many rated races it counts and when it last changed, under the game's user id for your gamertag (an id made from the gamertag itself).

A game may also have **leaderboards** on Infinity. For each player on one, Infinity keeps the **account number**, the **gamertag** and the **results**: the score, the few numbers the game shows beside it, and when. Anyone who plays that game with an Infinity account can see them.

## What is only held while it runs

Who's online, which game and server you're playing on, seats and the queue, the game lobbies, game invitations (up to 5 minutes), Discord sign-ins under way (up to 10 minutes, with the details Discord sent), rate-limit counters keyed by your IP address or your Discord account's id, and a daily count of which programs and versions use Infinity (never of who uses them). These live in memory and are gone when the server restarts.

## Logs

The servers' logs can contain your gamertag, the game's user id and sometimes your IP address. They're used to fix problems and look into reports, and are deleted after **about 7 days**.

## Voice chat

Where a game has voice chat, it works only in **friend rooms**, not in matchmade lobbies. Your voice is relayed live to the players in your room, only while voice chat is on. The server forwards the audio without decoding it and **never records or stores** it. Your mute list stays on your computer.

## Camera

Where a game has the camera, it is **off** until you turn it on in the mod's settings and say yes when the game asks. It works only in a friend room: small pictures are relayed live to the players in that room who are your **mutual friends** and who chose to see cameras. Muting a player hides their camera and stops yours going to them. The server forwards the pictures without decoding them and **never records or stores** them.

## Who sees what

Your friends see whether you're playing, online or offline, and which game and server you're playing on. Players in your lobby see your gamertag. In a friend room they can hear you, and your mutual friends there can see your camera if it's on. The game connects the players in a lobby to each other, directly or through the server's relay, so they may also see your IP address, as in any online game. Anyone can look up whether a gamertag is registered. Only the host sees reports.

The **Infinity portal** (https://infinity.anarqz.dev) is a public website: anyone can see it. For the official servers it shows:

- each **lobby** that is open (friend rooms too): what kind it is, whether it's waiting for players, voting for the next course or racing, the course, when the race started, how many seats are taken, and the **gamertag and Discord avatar** of each player in it. Never a lobby's code or anyone's IP address;
- a game's **leaderboard**: every ranked player's **gamertag, Discord avatar, rating (VR) and number of rated races**.

Its pages are made from copies refreshed every 1 to 10 minutes, not live. A deleted or banned gamertag drops off them at the next copy. A player without a Discord avatar shows Discord's default picture.

## The server list

The official servers list themselves in the Beholder, the public server directory, with their name, address and how many seats are taken. For these games the directory lists servers only: no gamertags and no IP addresses of players. Like any website, it sees the IP address your mod asks from.

## How long it's kept

- An account you haven't signed in to for **365 days** is deleted as described under "Your choices", and its gamertag is free for anyone at once.
- A gamertag that isn't tied to a Discord account is deleted after **24 hours**, counted from when it was made or untied: one that was never tied is erased completely, with its account number, friends, requests, policy acceptance and the reports it filed; one that was tied before is deleted as described under "Your choices". After you delete your account or untie a gamertag in Discord, you can make a new one 30 minutes later.
- A gamertag you gave up by a rename or a delete stays reserved for your account for **60 days**: nobody else can register it, and you can take it back. After that, anyone can. It stays in your account's list of former gamertags.
- The **moderation record** of a deleted account (see "Your choices") is kept without an end date, so that deleting an account is no way around a ban or a report.
- Reports are deleted **90 days** after they're filed, reviewed or not.
- A rating (VR) on an official server stays in that server's database while the server keeps ratings, also after your account is deleted, but without a gamertag it's shown nowhere. Since its id is made from the gamertag, someone who later registers the same gamertag would get it; ask the host to remove it.
- Results on a leaderboard stay while that leaderboard and your account do. They're deleted **about 2 days** after your account is.
- A banned gamertag, and its Discord account's id, stay banned until the host lifts it, even if the account is deleted. A banned IP address is deleted after **14 days**.
- Logs are kept **about 7 days**. So are backup copies of Infinity's database and leaderboards, on the server itself. Vultr also keeps a copy of the whole server for about 2 days.
- Accounts made on an official server **before Infinity** (gamertag, PIN hash, friends, requests, reports and policy acceptance) are still in that server's old database and its backups. Infinity doesn't use them. They have no deletion date yet: the host keeps them until the move to Infinity is settled, and this policy will say when they're deleted.

## Your choices

**Deleting your account**, in #my-account in the Infinity Discord server, deletes your PIN, device keys, play keys, the tie to your Discord account, your avatar, the rules you agreed to, your policy acceptance and your friends and requests, right away and for **every** game that uses Infinity. Your results on Infinity's leaderboards follow within about 2 days. A backup copy may hold them for about 9 more days. You can't delete a gamertag and keep the account: you can rename it there instead (once every 60 days).

So that deleting an account is no way around a ban or a report, Infinity keeps its **moderation record**: the account number, its gamertag and former gamertags, the id of the Discord account it was tied to, when it was made and deleted, and, kept as they would be anyway, its bans and the reports filed by or about it. Nobody can sign in to a deleted account, and it shows up nowhere. Signing in with Discord again with the same Discord account brings the account back, with its record (and its gamertag, if it's still free), but not the friends, keys, acceptances and results that were deleted.

It doesn't delete an old account from before Infinity (see above). It takes your own Discord account, so nobody else can do it for you, not even with your PIN. Data a game server keeps about you by itself is not deleted with it: ask that server's host. A server that has your account number can ask Infinity whether the account still exists, so its host can delete what it keeps.

You can withdraw a report while it waits for review. You can **withdraw your acceptance of this policy** in the mod; the server may then stop giving you a seat until you accept again. Reports other players filed about you are kept until they expire, so the host can review them.

## Who else is involved

Infinity, the official game servers and the server list run on virtual machines at **Vultr** in São Paulo, Brazil, which keeps a daily copy of them. **Cloudflare** looks after their web addresses (DNS), and visits to the Infinity portal's website go through it; your game connection and sign-ins don't. **Discord** carries the Discord sign-in, and the `/link` command to the Infinity bot, which runs on the host's own server. Updates and bug reports are on **GitHub**. Each of these companies has its own privacy policy.

## Bug reports

A bug or crash report made in the mod is a file on your computer (your PIN and device key are left out). It's only shared if you attach it to a GitHub issue yourself, and issues are public.

## Changes and questions

When this policy changes, the mod asks you to accept it again. Changes are dated here and kept in the project's history on GitHub. For questions, open an issue in one of the projects at https://github.com/InfinityMP, without personal details in it.
