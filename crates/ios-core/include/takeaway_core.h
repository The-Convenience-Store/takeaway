// The Rust core as the phone apps call it. Keep in step with src/lib.rs.
//
// Strings are UTF-8. Every returned string is the caller's: pass it once to takeaway_string_free.
// Calls block on the database, so make them off the main thread. A core can be shared by threads,
// but nothing may use it during or after takeaway_close.
#ifndef TAKEAWAY_CORE_H
#define TAKEAWAY_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct TakeawayCore TakeawayCore;

// Opens the note database in the app's private folders, creating or migrating it first.
// Returns NULL on failure and puts the reason in *error, if error is not NULL.
TakeawayCore *takeaway_open(const char *application_support, const char *documents, char **error);

// These return JSON: {"ok": ...} or {"error": "..."}. Locked notes are left out and cannot be read.
// ok is an array of notes, newest first, at most 500 a call.
char *takeaway_list_notes(const TakeawayCore *core, uint32_t limit, uint32_t offset);
// ok is the note, or null if there is none: its memo and summaries as Markdown, its action items, and
// its transcript as lines of speaker, start_ms (both null for text kept without its words) and text.
// memo_text is the memo as plain text, one line per block, for takeaway_save_memo. clean_copy is the
// transcript without filler words, as speaker and text. A summary has template_id and
// template_title, null when it has none.
// ok.cut_off is true when one of the note's recordings was cut off, which only a crash or a forced
// quit does, not a full disk.
char *takeaway_read_note(const TakeawayCore *core, const char *note_id);
// ok is false when nothing changed because the note no longer holds the item: read it again.
char *takeaway_set_action_item_done(const TakeawayCore *core, const char *item_id, bool done);
// Removes a meeting for good, with its sound and what waits to be sent. Cancel its requests first.
// ok is false when there was no such meeting.
char *takeaway_delete_note(const TakeawayCore *core, const char *note_id);
// Saves a shared audio file as a new note, to be sent like a recording. ok is the note id, or null for a
// file that can't be read in full; an error is worth trying again. Slow for a long file, and recording
// can't start meanwhile, so call it off the main thread.
char *takeaway_import_audio(const TakeawayCore *core, const char *path, const char *title);
// ok is every action item, open ones first, at most 500: id, text, done, due_at, assignee, and the
// note it is in, as note_id, note_title and note_at.
char *takeaway_list_action_items(const TakeawayCore *core);
// ok is an array of path, name and parent_path (null at the top), by path. A folder that only a
// locked note is in is left out.
char *takeaway_list_folders(const TakeawayCore *core);
// Like takeaway_list_notes, for a folder's path and the folders inside it.
char *takeaway_list_folder_notes(const TakeawayCore *core, const char *folder, uint32_t limit,
                                 uint32_t offset);

// Like takeaway_list_notes: those whose title, memo, summaries or transcript hold every word.
char *takeaway_search_notes(const TakeawayCore *core, const char *words, uint32_t limit);
// ok is an array of id and title, in the Mac's order. A title can be empty.
char *takeaway_list_templates(const TakeawayCore *core);

// Saves all of My notes as typed. base is the memo_text it was read as, or the text last saved. ok is
// false when nothing was saved because the note changed, was locked or is gone: read it again.
char *takeaway_save_memo(const TakeawayCore *core, const char *note_id, const char *text,
                         const char *base);
// ok is the timed meetings of the coming week that have not ended: id, title, started_at, ended_at,
// is_all_day, location, meeting_link, and note_id (null if it has none, or a locked one).
char *takeaway_list_events(const TakeawayCore *core);
// Finds the event's note, or makes it. ok is its id; a locked note is an error.
char *takeaway_note_for_event(const TakeawayCore *core, const char *event_id);

// Recording. The app's microphone code is the only caller these need (swift/Microphone.swift on iPhone).
typedef enum {
    TAKEAWAY_MIC_INTERRUPTED = 0, // a call or another app took it, or it would not start
    TAKEAWAY_MIC_RESUMABLE = 1,   // the system says recording may go on
    TAKEAWAY_MIC_REBUILT = 2,     // a headset came or went, or the media services restarted
    TAKEAWAY_APP_ACTIVE = 3,      // the app is in front again
    TAKEAWAY_MIC_MISSED = 4,      // saving fell behind and sound was thrown away
    TAKEAWAY_MIC_PAUSED = 5,      // the person pressed Pause: only the next one starts it again
    TAKEAWAY_MIC_UNPAUSED = 6,
} TakeawayMicEvent;

typedef enum {
    TAKEAWAY_MIC_DO_NOTHING = 0,
    TAKEAWAY_MIC_STOP = 1,
    TAKEAWAY_MIC_START = 2, // with a new engine, replacing any old one
} TakeawayMicAction;

// Records into the note, or into a new one with this title when note_id is NULL. ok is the note's id.
char *takeaway_recording_start(const TakeawayCore *core, const char *title, const char *note_id);
// The clock that heard_at below is read from. Fast enough for the microphone's callback.
uint64_t takeaway_clock_ms(void);
// Mono samples at any rate; heard_at is when the last of them arrived. This waits for the disk, so
// never call it from the microphone's callback. False means the sound is not being saved: stop, and show the problem.
bool takeaway_recording_write(const TakeawayCore *core, const float *samples, size_t count,
                              uint32_t sample_rate, uint64_t heard_at);
// Takes a TakeawayMicEvent, returns the TakeawayMicAction to take.
int32_t takeaway_recording_event(const TakeawayCore *core, int32_t event);
// ok is null, or note_id, started_at (ms since 1970), interrupted, and problem (null if none).
char *takeaway_recording_status(const TakeawayCore *core);
// Returns once the sound is on disk. ok is the note's id, or null if nothing was recording.
char *takeaway_recording_stop(const TakeawayCore *core);
// Recordings whose sound waits to be transcribed, newest first: note_id, started_at, saved_ms,
// refused (some of it could not be transcribed; there is no call to try it again yet), and other_account (it waits
// for whoever recorded it to sign in).
// Also saves what a crash or a forced quit left half written. The first call belongs at launch, before
// the app records, and only the app itself may call it: an extension would take pieces the app is
// still writing.
// cut_off is true only after a crash or a forced quit, not after a full disk.
char *takeaway_waiting_recordings(const TakeawayCore *core);

// Sign-in. The app's sign-in code is the only caller these need (swift/Account.swift on iPhone). A request is id, url and form: post
// the form to the url, then pass the answer to takeaway_account_answer.
//
// Before the rest, with what the phone's secure storage (the Keychain on iPhone) holds, or NULL for nothing. ok says if someone is signed
// in. An error means the saved value can't be read: keep it, and try again later.
char *takeaway_account_open(const TakeawayCore *core, const char *issuer, const char *client_id,
                            const char *redirect, const char *saved);
// ok is the address of the page to show. provider is NULL, or "google" or "github".
char *takeaway_sign_in(const TakeawayCore *core, const char *provider);
// Takes the address the page came back to. ok is a request.
char *takeaway_sign_in_came_back(const TakeawayCore *core, const char *address);
// ok holds one of: token; request, to be answered before asking again; signed_out; or nothing while
// a request is under way. refused is NULL, or a token that was just answered 401.
char *takeaway_token(const TakeawayCore *core, const char *refused);
// status is 0 when no answer came. ok holds save: what the secure storage must hold from now on, or null
// when nothing changed.
char *takeaway_account_answer(const TakeawayCore *core, uint64_t id, uint16_t status,
                              const uint8_t *body, size_t length);
// Signs out at once, also offline. Empty the secure storage, then make ok's request, if it holds one.
char *takeaway_sign_out(const TakeawayCore *core);

// Uploads. The app's upload code is the only caller these need (swift/Uploader.swift on iPhone).
// takeaway_pending_uploads is for one caller at a time. Every request carries
// "Authorization: Bearer <token>". With a file: POST it to stt/jobs?meeting_id=<note_id> with
// Content-Type: <content_type>, x-takeaway-chunk: <name>, and x-takeaway-retranscribe: 1 when
// retranscribe is true. Without one: GET stt/jobs/<name>.
// in_flight is a JSON array of the names
// still under way. ok is a list of note_id, name, file, content_type and retranscribe: send the file, or when it
// is null only ask about the name. Saves the transcript of every recording that is complete.
char *takeaway_pending_uploads(const TakeawayCore *core, const char *in_flight);
// status is 0 when no answer came. ok is "go_on", "wait", "renew" (the token was refused) or "stop"
// (out of hours).
char *takeaway_upload_answered(const TakeawayCore *core, const char *note_id, const char *name,
                               bool sent_file, uint16_t status, const uint8_t *body, size_t length);

// Written notes, sent by the same code. The request is a POST to llm/messages with
// "Authorization: Bearer <token>", Content-Type: application/json, anthropic-version: 2023-06-01,
// x-takeaway-task: enhance and x-takeaway-feature: meeting_summary. A note is offered until it is
// answered, so don't send one that is already under way, and after "wait" try it again only at the
// next launch.
// ok is a list of note_id and body: the JSON to
// POST to /llm/messages for a transcribed recording that has no notes yet.
char *takeaway_pending_notes(const TakeawayCore *core);
// status is 0 when no answer came; body is the whole stream. ok is as takeaway_upload_answered.
char *takeaway_notes_answered(const TakeawayCore *core, const char *note_id, uint16_t status,
                              const uint8_t *body, size_t length);

void takeaway_string_free(char *string);
void takeaway_close(TakeawayCore *core);

#endif
