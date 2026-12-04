# YouTube Study

A personal Chrome extension for learning from YouTube with Claude Code, your Claude Pro/Max, ChatGPT or Google subscription, or your own OpenAI, Gemini, Claude API or Together AI key. Pause a video, open the extension side panel, and ask a question like “What does context window mean here?” Claude uses the nearby captions to explain the concept in plain language, with a short example drawn as a small diagram. A **Map** tab splits the whole video into parts you can jump between and ask about.

## Install

1. Extract this ZIP to a folder you can keep. Have Google Chrome 123+ and Rust 1.82 or newer ([rustup.rs](https://rustup.rs)). To answer with Claude Code, also have an up-to-date Claude Code CLI; check it from a terminal with `claude -p 'Say hello'`. Without Claude Code you can connect an API key instead.
2. Open `chrome://extensions`, turn on **Developer mode**, choose **Load unpacked**, then select this project's `extension` folder. The manifest pins the extension ID to `icblfonninechhmjeifbgafconhjhjhc`, so the card should show that ID.
3. In a terminal, change to the extracted project directory and run `cargo run --release --manifest-path host/Cargo.toml -- install icblfonninechhmjeifbgafconhjhjhc`. It builds the Rust helper, copies it to your user data folder, and registers it with Chrome. If Claude Code is outside the terminal's PATH, add `--claude` with its full path. On Windows this registers the helper for the current user; restart Chrome if the side panel still says the helper is missing.
4. Open a regular YouTube watch page, then open **YouTube Study** from Chrome's extensions menu. On an existing tab, refresh YouTube if the player isn't detected.
5. For immediate context after jumping into a video, choose **Open transcript** when the panel says it can't hear the video. If needed, expand YouTube's description and select **Show transcript**. If you're watching continuously, turn on **CC** and let the extension collect recent lines. Pause, type the question, and press Enter (or the round send button).
6. To use a subscription, click the key button at the top of the panel and choose **Sign in with Claude**, **Sign in with ChatGPT** or **Sign in with Google**. The sign-in page opens in a new tab; finish it there and the panel picks it up. For Google sign-in, first run the install command with `GOOGLE_OAUTH_CLIENT_ID` and `GOOGLE_OAUTH_CLIENT_SECRET` set (the same values 9Router uses).
   To use an API key instead, open the same screen, paste an API key and choose **Save and check**. The helper checks the key with the provider before saving it. Pick which model answers from the list under your question; maps use the same choice.
7. To map a whole video, open the **Map** tab. It needs the YouTube transcript; the panel opens it for you when it can. The map is built once per video (about 20 seconds) and saved in the extension's local storage.

After updating the extension files, click the reload button on the extension card in `chrome://extensions`. After updating anything in `host/`, run the install command again, because it copies the helper into its own folder.

Chrome starts the helper on demand, one request at a time; there is no web server. For Claude Code it runs a separate `claude -p` request with tools disabled and session persistence off. For an API account it calls that provider directly (OpenAI, Anthropic, Google Gemini or Together AI), following OmniRouter's pattern of one key per provider and a fixed model list per provider. The question, video title/ID, playback state, and nearby caption text or your pasted quote are sent to the account you picked only when you ask. Building a map sends the video's transcript the same way.

API keys are saved only in the helper's folder (`accounts.json`, readable by your user only on macOS and Linux). Chrome never stores them, and the helper never sends a key back to the extension; the panel only sees the last four characters. Subscription sign-in is ported from [9Router](https://github.com/decolua/9router): the helper signs in the way Claude Code, the Codex CLI and the Gemini CLI do (OAuth with PKCE and a short-lived callback on `localhost`, port 1455 for ChatGPT), stores the tokens next to the API keys, and refreshes them under a lock so two requests never spend one refresh token. **This is not an officially supported way to use those subscriptions.** 9Router flags the same risk: Anthropic, OpenAI or Google may restrict or ban an account used this way. The panel says so and asks you to agree once before the first sign-in. Signing out only deletes the tokens on this computer.

## Context and limits

- The panel reads playback time, playing or paused state, buffering, seeking, ads, duration, and speed from the main video player. Questions are anchored to the timestamp at submission.
- Caption context includes up to 30 lines from the preceding 90 seconds. An open YouTube transcript supplies timestamped lines immediately. Otherwise, the extension samples visible CC while you watch and clears sampled lines when you seek or change videos. CC timestamps are approximate.
- Caption and transcript detection depends on YouTube's current page markup. If neither source is usable, paste a quote or ask for a general explanation. YouTube Study does not transcribe audio. Live streams, Shorts, embeds, and Chrome Web Store installation are outside this version's supported scope.
- The panel shows the latest answer for each video. A follow-up includes your previous question and answer so "Explain it simpler" works. The clock button lists this session's questions for the current video; they are not saved after Chrome closes.
- **Text + diagram** asks Claude for a short structured answer with a 2–5 step diagram. If Claude's reply can't be read as that structure, the panel shows it as plain text. **Text** skips the diagram.
- Asking from a map part sends that part's transcript lines instead of the last 90 seconds, and the answer says so.
- The model list comes from OmniRouter's catalog and is fixed in `host/src/ai.rs`. If a provider renames a model, the panel says the key can't use it; pick another model and update the list.
- If the helper is unavailable, rerun the install command. If Claude Code fails, run `claude -p 'Say hello'` in a terminal; the panel's **Show details** shows Claude Code's own message.

## Verify

Run `node --test tests/player.test.cjs` and `cargo test --manifest-path host/Cargo.toml` from this folder. The tests simulate YouTube's page, check the reply clean-up, and run the built helper end to end through its framed native messages with a fake Claude CLI, the account requests and the installer.

On your Mac, open a captioned video, play then pause, and check that the panel timestamp and state match. Open the transcript, jump to a new timestamp, and ask about a nearby line. Confirm that the reply links back to the question's timestamp. Switch videos and confirm the previous answer clears (with Undo). Open the Map tab, let it build, click a part, and use **Ask about this part** and **Jump to**.

## Remove

Remove the unpacked extension from Chrome. On macOS, remove `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.youtube_study.claude.json` and `~/Library/Application Support/YouTube Study`. On Linux, the corresponding defaults are `~/.config/google-chrome/NativeMessagingHosts/com.youtube_study.claude.json` and `~/.local/share/youtube-study`. On Windows, remove `%LOCALAPPDATA%\YouTube Study` and the current-user registry key `Software\Google\Chrome\NativeMessagingHosts\com.youtube_study.claude`.
