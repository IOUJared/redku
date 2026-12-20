pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

// Notification history shared by the tray/bar panels. The notification
// owner records every notification: in GPUI mode the daemon server writes
// the cache and streams `history` frames on the `notifications` topic; in
// QML fallback mode this singleton records each Notifs.notificationRecorded
// signal and writes the same cache file. Both modes expose one newest-first
// list with app name, summary, body, arrival time and actions. Persisted
// caches are validated strictly (corrupt data degrades to empty), stored
// with owner-only permissions, and images are copied into a history-owned
// directory so closing a popup cannot break the history entry.
Singleton {
    id: root

    readonly property bool daemonMode: Config.styleOwnsNotifications
    readonly property string cacheDir: (Quickshell.env("XDG_CACHE_HOME") || (Quickshell.env("HOME") + "/.cache")) + "/redku/notifications"
    readonly property string cachePath: cacheDir + "/history.json"
    readonly property string imagesDir: cacheDir + "/history-images"
    readonly property string sockPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/redku-shell.sock"

    property var entries: []
    property real nextId: 1
    property bool loaded: false
    property bool dirReady: false
    property string pendingCacheWrite: ""
    property string lastSaved: ""
    property var liveById: ({})   // fallback: NotificationServer id -> entry id
    property var liveEntry: ({})  // fallback: entry id -> live Notification
    property var items: []
    property var imageJobs: []
    property bool imageJobRunning: false
    property bool pruning: false
    property int imageSeq: 0
    property bool chmodPending: false
    // Rust's `id`/`nextId` are u32; u32::MAX is reserved so allocation always
    // has a representable successor. Keep both writers on the same ranges.
    readonly property real maxHistoryId: 4294967294
    readonly property real maxImageBytes: 33554432
    readonly property real maxSafeInteger: 9007199254740991

    function sortEntries(list) {
        var copy = list.slice();
        copy.sort(function(a, b) {
            var da = Number(a.arrivalMs || 0);
            var db = Number(b.arrivalMs || 0);
            if (db !== da) return db - da;
            return Number(b.id || 0) - Number(a.id || 0);
        });
        return copy;
    }

    function isFiniteNumber(value) {
        return typeof value === "number" && isFinite(value);
    }

    function isInteger(value) {
        return root.isFiniteNumber(value) && Math.floor(value) === value;
    }

    function isHistoryId(value) {
        return root.isInteger(value) && value >= 1 && value <= root.maxHistoryId;
    }

    function isI32(value) {
        return root.isInteger(value) && value >= -2147483648 && value <= 2147483647;
    }

    function isU64ish(value) {
        return root.isInteger(value) && value >= 0 && value <= root.maxSafeInteger;
    }

    function validAction(action) {
        return action !== null && typeof action === "object" && !Array.isArray(action)
            && typeof action.key === "string" && typeof action.label === "string";
    }

    function validStoredEntry(entry) {
        if (entry === null || typeof entry !== "object" || Array.isArray(entry))
            return false;
        if (!root.isHistoryId(entry.id))
            return false;
        if (typeof entry.appName !== "string" || typeof entry.summary !== "string"
                || typeof entry.body !== "string" || typeof entry.appIcon !== "string")
            return false;
        if (entry.category !== undefined && typeof entry.category !== "string")
            return false;
        if (entry.desktopEntry !== undefined && typeof entry.desktopEntry !== "string")
            return false;
        if (entry.imagePath !== undefined && typeof entry.imagePath !== "string")
            return false;
        if (entry.soundName !== undefined && typeof entry.soundName !== "string")
            return false;
        if (entry.suppressSound !== undefined && typeof entry.suppressSound !== "boolean")
            return false;
        if (entry.value !== undefined && entry.value !== null && !root.isI32(entry.value))
            return false;
        if (!root.isInteger(entry.urgency) || entry.urgency < 0 || entry.urgency > 255)
            return false;
        if (!root.isI32(entry.expireTimeout))
            return false;
        if (typeof entry.transient !== "boolean")
            return false;
        if (!root.isU64ish(entry.arrivalMs))
            return false;
        if (!Array.isArray(entry.actions))
            return false;
        for (var i = 0; i < entry.actions.length; i++)
            if (!root.validAction(entry.actions[i]))
                return false;
        return true;
    }

    function normalizedEntries(rawList) {
        if (!Array.isArray(rawList))
            return null;
        var list = [];
        var seen = {};
        for (var i = 0; i < rawList.length; i++) {
            var raw = rawList[i];
            if (!root.validStoredEntry(raw))
                return null;
            var key = String(raw.id);
            if (seen[key] === true)
                return null;
            seen[key] = true;
            list.push(root.cleanRecord(raw));
        }
        list = root.sortEntries(list);
        if (list.length > 100)
            list = list.slice(0, 100);
        return list;
    }

    function decorate(entry) {
        var source = entry || {};
        var rawActions = source.actions || [];
        var actions = [];
        for (var i = 0; i < rawActions.length; i++) {
            var raw = rawActions[i] || {};
            var key = String(raw.key !== undefined ? raw.key : (raw.identifier || ""));
            var label = String(raw.label !== undefined ? raw.label : (raw.text || ""));
            actions.push({
                key: key,
                label: label,
                identifier: key,
                text: label,
                invoke: (function(e, k) {
                    return function() { root.invoke(e, k); };
                })(entry, key)
            });
        }
        var visible = [];
        for (var j = 0; j < actions.length; j++)
            if (actions[j].identifier !== "default" && actions[j].text.length > 0)
                visible.push(actions[j]);
        var shown = {
            id: Number(source.id || 0),
            appName: source.appName || "",
            appIcon: source.appIcon || "",
            summary: source.summary || "",
            body: source.body || "",
            actions: actions,
            visibleActions: visible,
            urgency: source.urgency === undefined ? 1 : Number(source.urgency),
            category: source.category || "",
            desktopEntry: source.desktopEntry || "",
            expireTimeout: source.expireTimeout === undefined ? -1 : Number(source.expireTimeout),
            transient: source.transient === true,
            imagePath: source.imagePath || "",
            image: source.imagePath || source.image || "",
            soundName: source.soundName || "",
            suppressSound: source.suppressSound === true,
            arrivalMs: Number(source.arrivalMs || 0),
            dismiss: (function(e) {
                return function() { root.dismiss(e); };
            })(entry)
        };
        return shown;
    }

    function rebuildItems() {
        var out = [];
        for (var i = 0; i < root.entries.length; i++)
            out.push(root.decorate(root.entries[i]));
        root.items = out;
    }

    function timeLabel(entry) {
        return Notifs.timeLabel(entry);
    }

    function cleanRecord(entry) {
        var actions = [];
        var rawActions = entry.actions || [];
        for (var i = 0; i < rawActions.length; i++) {
            var a = rawActions[i] || {};
            actions.push({
                key: String(a.key !== undefined ? a.key : (a.identifier || "")),
                label: String(a.label !== undefined ? a.label : (a.text || ""))
            });
        }
        return {
            id: Number(entry.id || 0),
            appName: entry.appName || "",
            appIcon: entry.appIcon || "",
            summary: entry.summary || "",
            body: entry.body || "",
            actions: actions,
            urgency: entry.urgency === undefined ? 1 : Number(entry.urgency),
            category: entry.category || "",
            desktopEntry: entry.desktopEntry || "",
            expireTimeout: entry.expireTimeout === undefined ? -1 : Number(entry.expireTimeout),
            transient: entry.transient === true,
            imagePath: entry.imagePath || "",
            soundName: entry.soundName || "",
            suppressSound: entry.suppressSound === true,
            arrivalMs: Number(entry.arrivalMs || 0)
        };
    }

    function writeCacheText(state) {
        // Permissions are tightened in FileView.onSaved, after the atomic
        // temp-write+rename has actually completed.
        cacheFile.setText(state);
    }

    function saveCache() {
        if (root.daemonMode || !root.loaded)
            return;
        var clean = [];
        for (var i = 0; i < root.entries.length; i++)
            clean.push(root.cleanRecord(root.entries[i]));
        var state = JSON.stringify({ version: 1, nextId: root.nextId, entries: clean });
        if (state === root.lastSaved)
            return;
        root.lastSaved = state;
        if (root.dirReady)
            root.writeCacheText(state);
        else
            root.pendingCacheWrite = state;
    }

    function touchCachePermissions() {
        if (root.daemonMode)
            return;
        if (chmodProc.running) {
            root.chmodPending = true;
            return;
        }
        chmodProc.running = true;
    }

    function loadCache() {
        var text = cacheFile.text() || "";
        root.entries = [];
        root.nextId = 1;
        if (text.length > 0) {
            var valid = false;
            try {
                var parsed = JSON.parse(text);
                if (parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)
                        && parsed.version === 1
                        && root.isHistoryId(parsed.nextId)) {
                    var list = root.normalizedEntries(parsed.entries);
                    if (list !== null) {
                        root.entries = list;
                        var maxId = 0;
                        for (var j = 0; j < root.entries.length; j++)
                            maxId = Math.max(maxId, Number(root.entries[j].id || 0));
                        var next = Number(parsed.nextId);
                        if (maxId < root.maxHistoryId)
                            next = Math.max(next, maxId + 1);
                        root.nextId = root.isHistoryId(next) ? next : 1;
                        valid = true;
                    }
                }
            } catch (e) {
                valid = false;
            }
            if (!valid) {
                // Corrupt cache degrades to empty history; the next change
                // overwrites it with a clean store.
                root.entries = [];
                root.nextId = 1;
            }
        }
        root.lastSaved = text;
        root.loaded = true;
        root.rebuildItems();
    }

    function applyDaemonFrame(line) {
        try {
            var frame = JSON.parse(line);
            if (!frame || typeof frame !== "object" || !Array.isArray(frame.history))
                return;
            var list = root.normalizedEntries(frame.history);
            if (list === null)
                return;
            root.entries = list;
            root.loaded = true;
            root.rebuildItems();
        } catch (e) {
            // Malformed frame: keep the last good history.
        }
    }

    function recordFromNotification(n) {
        var rawActions = n.actions || [];
        var actions = [];
        for (var i = 0; i < rawActions.length; i++) {
            var a = rawActions[i] || {};
            actions.push({
                key: String(a.identifier !== undefined ? a.identifier : (a.key || "")),
                label: String(a.text !== undefined ? a.text : (a.label || ""))
            });
        }
        var hints = n.hints || {};
        var arrivals = Notifs.arrivalMs || {};
        var image = n.image || "";
        if ((typeof image !== "string" || image.length === 0) && hints["image-path"] !== undefined)
            image = String(hints["image-path"]);
        return {
            id: 0,
            appName: n.appName || "",
            appIcon: n.appIcon || "",
            summary: n.summary || "",
            body: n.body || "",
            actions: actions,
            urgency: n.urgency === undefined ? 1 : Number(n.urgency),
            category: n.category || "",
            desktopEntry: n.desktopEntry || "",
            expireTimeout: n.expireTimeout === undefined ? -1 : Number(n.expireTimeout),
            transient: n.transient === true,
            imagePath: image,
            soundName: hints["sound-name"] || "",
            suppressSound: hints["suppress-sound"] === true,
            arrivalMs: Number(arrivals[n.id] || Date.now())
        };
    }

    function allocateId() {
        var used = {};
        for (var i = 0; i < root.entries.length; i++)
            used[String(root.entries[i].id)] = true;
        var candidate = root.isHistoryId(root.nextId) ? Number(root.nextId) : 1;
        var attempts = root.entries.length + 1;
        for (var attempt = 0; attempt < attempts; attempt++) {
            if (used[String(candidate)] !== true) {
                root.nextId = candidate >= root.maxHistoryId ? 1 : candidate + 1;
                return candidate;
            }
            candidate = candidate >= root.maxHistoryId ? 1 : candidate + 1;
        }
        return 1;
    }

    function isHistoryImagePath(path) {
        if (typeof path !== "string" || path.indexOf(root.imagesDir + "/") !== 0)
            return false;
        var rest = path.substring(root.imagesDir.length + 1);
        return rest.length > 0 && rest.indexOf("/") < 0 && rest.indexOf("..") < 0
            && rest.indexOf("notif-") === 0;
    }

    function isImageReferenced(path) {
        if (typeof path !== "string" || path.length === 0)
            return false;
        for (var i = 0; i < root.entries.length; i++)
            if (root.entries[i].imagePath === path)
                return true;
        return false;
    }

    function decodePercent(value) {
        if (value.indexOf("%") < 0)
            return value;
        try {
            return decodeURIComponent(value);
        } catch (e) {
            return value;
        }
    }

    function localImagePath(source) {
        if (typeof source !== "string" || source.length === 0)
            return "";
        if (source.indexOf("file://") === 0)
            source = root.decodePercent(source.substring(7));
        else if (source.indexOf("://") >= 0)
            return "";
        if (source.charAt(0) !== "/")
            return "";
        if (source.indexOf(root.imagesDir + "/") === 0)
            return "";
        return source;
    }

    function imageExtension(path) {
        var slash = path.lastIndexOf("/");
        var dot = path.lastIndexOf(".");
        if (dot > slash && dot < path.length - 1) {
            var ext = path.substring(dot + 1);
            for (var i = 0; i < ext.length; i++) {
                var code = ext.charCodeAt(i);
                var digit = code >= 48 && code <= 57;
                var upper = code >= 65 && code <= 90;
                var lower = code >= 97 && code <= 122;
                if (!digit && !upper && !lower)
                    return ".img";
            }
            if (ext.length <= 8)
                return "." + ext;
        }
        return ".img";
    }

    function scheduleImageCopy(entryId, source) {
        if (root.daemonMode)
            return;
        var local = root.localImagePath(source);
        if (local.length === 0)
            return;
        var seq = root.imageSeq + 1;
        root.imageSeq = seq;
        var target = root.imagesDir + "/notif-" + entryId + "-" + seq + root.imageExtension(local);
        var q = root.imageJobs.slice();
        q.push({
            kind: "copy",
            id: Number(entryId),
            source: local,
            fallback: source,
            target: target
        });
        root.imageJobs = q;
        root.pumpImageJobs();
    }

    function scheduleImageRemove(target) {
        // Daemon-owned history images are deleted only by the daemon; the
        // QML side never removes files from the daemon's cache directory.
        if (root.daemonMode)
            return;
        if (!root.isHistoryImagePath(target) || root.isImageReferenced(target))
            return;
        var q = root.imageJobs.slice();
        q.push({ kind: "remove", target: target });
        root.imageJobs = q;
        root.pumpImageJobs();
    }

    // Drop queued (not yet started) copy jobs for an entry without touching
    // an active job; its completion handler removes the orphan target.
    function dropQueuedCopies(predicate) {
        if (root.imageJobs.length === 0)
            return;
        var q = root.imageJobs.slice();
        var start = root.imageJobRunning ? 1 : 0;
        var kept = q.slice(0, start);
        for (var i = start; i < q.length; i++) {
            var job = q[i];
            if (job && job.kind === "copy" && predicate(job)) {
                // Never started, so no file exists for this target.
            } else {
                kept.push(job);
            }
        }
        root.imageJobs = kept;
    }

    function pumpImageJobs() {
        if (root.daemonMode || root.imageJobRunning || root.pruning)
            return;
        while (root.imageJobs.length > 0) {
            var job = root.imageJobs[0];
            if (job && job.kind === "remove"
                    && (!root.isHistoryImagePath(job.target)
                        || root.isImageReferenced(job.target))) {
                var stale = root.imageJobs.slice();
                stale.shift();
                root.imageJobs = stale;
                continue;
            }
            root.imageJobRunning = true;
            imageProc.job = job;
            if (job.kind === "copy") {
                // Bound the copy to a regular file <= 32 MiB, use a timeout so
                // a blocking special file cannot wedge the queue, and atomically
                // move a private (0600) temp file into place.
                var script = "umask 077; d=\"$1\"; t=\"$2\"; s=\"$3\"; tmp=\"$t.part\"; "
                    + "[ -f \"$s\" ] || exit 1; "
                    + "sz=$(stat -Lc %s -- \"$s\" 2>/dev/null) || exit 1; "
                    + "case \"$sz\" in \"\"|*[!0-9]*) exit 1;; esac; "
                    + "[ \"$sz\" -le 33554432 ] || exit 1; "
                    + "mkdir -p -- \"$d\" || exit 1; chmod 700 -- \"$d\" || exit 1; "
                    + "rm -f -- \"$t\" \"$tmp\"; "
                    + "( ulimit -f 65536 2>/dev/null; timeout 10 head -c 33554433 -- \"$s\" > \"$tmp\" ) || { rm -f -- \"$tmp\"; exit 1; }; "
                    + "csz=$(stat -Lc %s -- \"$tmp\" 2>/dev/null) || { rm -f -- \"$tmp\"; exit 1; }; "
                    + "[ \"$csz\" -le 33554432 ] && [ \"$csz\" = \"$sz\" ] || { rm -f -- \"$tmp\"; exit 1; }; "
                    + "chmod 600 -- \"$tmp\" || { rm -f -- \"$tmp\"; exit 1; }; "
                    + "mv -f -- \"$tmp\" \"$t\" || { rm -f -- \"$tmp\"; exit 1; }";
                imageProc.command = [
                    "sh", "-c", script, "sh",
                    root.imagesDir, job.target, job.source
                ];
            } else {
                imageProc.command = ["rm", "-f", "--", job.target];
            }
            imageProc.running = true;
            return;
        }
    }

    function imageCopySucceeded(job) {
        if (root.daemonMode || !job || job.kind !== "copy")
            return;
        var list = [];
        var changed = false;
        for (var i = 0; i < root.entries.length; i++) {
            var entry = root.entries[i];
            if (Number(entry.id) === job.id && entry.imagePath === job.fallback) {
                var copy = Object.assign({}, entry);
                copy.imagePath = job.target;
                list.push(copy);
                changed = true;
            } else {
                list.push(entry);
            }
        }
        if (changed) {
            root.entries = list;
            root.rebuildItems();
            root.saveCache();
        } else {
            // The entry was replaced/dismissed while copying: drop the orphan.
            root.scheduleImageRemove(job.target);
        }
    }

    function recordNotification(n) {
        if (root.daemonMode || !n)
            return;
        var liveKey = String(n.id);
        var entryId = root.liveById[liveKey];
        var record = root.recordFromNotification(n);
        var list = root.entries.slice();
        var found = -1;
        if (entryId !== undefined) {
            for (var i = 0; i < list.length; i++) {
                if (Number(list[i].id) === Number(entryId)) {
                    found = i;
                    break;
                }
            }
        }
        // Dedup-then-front by app/summary/body for a resend with a new live
        // id, mirroring Notifs.addPopup; the existing history row updates in
        // place instead of accumulating identical entries.
        if (found < 0) {
            for (var d = 0; d < list.length; d++) {
                if ((list[d].appName || "") === record.appName
                        && (list[d].summary || "") === record.summary
                        && (list[d].body || "") === record.body) {
                    found = d;
                    break;
                }
            }
        }
        var imagesToRemove = [];
        var droppedIds = [];
        if (found >= 0) {
            var previous = list[found];
            record.id = Number(previous.id);
            droppedIds.push(record.id);
            if (root.isHistoryImagePath(previous.imagePath) && previous.imagePath !== record.imagePath)
                imagesToRemove.push(previous.imagePath);
        } else {
            record.id = root.allocateId();
            droppedIds.push(record.id);
        }
        if (found >= 0)
            list[found] = record;
        else
            list.push(record);

        list = root.sortEntries(list);
        while (list.length > 100) {
            var dropped = list.pop();
            if (dropped) {
                droppedIds.push(Number(dropped.id));
                if (root.isHistoryImagePath(dropped.imagePath))
                    imagesToRemove.push(dropped.imagePath);
            }
        }
        root.entries = list;

        var byLive = {};
        for (var k in root.liveById) {
            if (Number(root.liveById[k]) !== record.id)
                byLive[k] = root.liveById[k];
        }
        byLive[liveKey] = record.id;
        root.liveById = byLive;
        var liveMap = Object.assign({}, root.liveEntry);
        liveMap[record.id] = n;
        root.liveEntry = liveMap;

        root.rebuildItems();
        root.saveCache();
        root.dropQueuedCopies(function(job) {
            return droppedIds.indexOf(Number(job.id)) >= 0;
        });
        for (var r = 0; r < imagesToRemove.length; r++)
            root.scheduleImageRemove(imagesToRemove[r]);
        if (root.localImagePath(record.imagePath).length > 0)
            root.scheduleImageCopy(record.id, record.imagePath);
    }

    function invoke(raw, key) {
        if (!raw)
            return;
        if (root.daemonMode) {
            root.send("notifications.invoke", {
                id: Number(raw.id || 0),
                action: String(key || "")
            });
            return;
        }
        var live = root.liveEntry[raw.id];
        if (!live || !live.actions)
            return;
        var wanted = String(key || "");
        for (var i = 0; i < live.actions.length; i++) {
            var a = live.actions[i] || {};
            if (String(a.identifier || "") === wanted) {
                if (typeof a.invoke === "function")
                    a.invoke();
                return;
            }
        }
    }

    function open(raw) {
        if (!raw)
            return;
        var actions = raw.actions || [];
        if (actions.length > 0) {
            root.invoke(raw, String(actions[0].key !== undefined ? actions[0].key : (actions[0].identifier || "")));
            return;
        }
        if (!root.daemonMode) {
            var live = root.liveEntry[raw.id];
            if (live && live.tracked !== undefined)
                live.tracked = false;
        }
    }

    function dismiss(raw) {
        if (!raw)
            return;
        var id = Number(raw.id || 0);
        var list = [];
        var removedImage = "";
        for (var i = 0; i < root.entries.length; i++) {
            if (Number(root.entries[i].id) !== id)
                list.push(root.entries[i]);
            else
                removedImage = root.entries[i].imagePath || "";
        }
        root.entries = root.sortEntries(list);
        root.dropQueuedCopies(function(job) { return Number(job.id) === id; });
        if (!root.daemonMode && removedImage.length > 0)
            root.scheduleImageRemove(removedImage);

        var live = root.liveEntry[id];
        if (live) {
            if (!root.daemonMode && typeof Notifs.dismiss === "function")
                Notifs.dismiss(live);
            var liveMap = Object.assign({}, root.liveEntry);
            delete liveMap[id];
            root.liveEntry = liveMap;
            var byLive = Object.assign({}, root.liveById);
            for (var k in byLive)
                if (Number(byLive[k]) === id)
                    delete byLive[k];
            root.liveById = byLive;
        }
        root.rebuildItems();
        if (root.daemonMode)
            root.send("notifications.dismiss", { id: id });
        else
            root.saveCache();
    }

    function clearAll() {
        var oldImages = [];
        if (!root.daemonMode) {
            for (var i = 0; i < root.entries.length; i++)
                if (root.isHistoryImagePath(root.entries[i].imagePath))
                    oldImages.push(root.entries[i].imagePath);
        }
        root.entries = [];
        root.liveById = {};
        root.liveEntry = {};
        root.dropQueuedCopies(function(job) { return true; });
        root.rebuildItems();
        for (var j = 0; j < oldImages.length; j++)
            root.scheduleImageRemove(oldImages[j]);
        if (root.daemonMode) {
            root.send("notifications.clear", {});
        } else {
            root.saveCache();
            if (typeof Notifs.clearAll === "function")
                Notifs.clearAll();
        }
    }

    function pruneOrphanImages() {
        if (root.daemonMode)
            return;
        var args = [
            "sh", "-c",
            "umask 077; d=\"$1\"; shift; "
                + "for f in \"$d\"/notif-*; do [ -e \"$f\" ] || continue; keep=0; "
                + "for k in \"$@\"; do [ \"$f\" = \"$k\" ] && { keep=1; break; }; done; "
                + "[ \"$keep\" = 1 ] || rm -f -- \"$f\"; done; "
                + "[ -d \"$d\" ] && chmod 700 -- \"$d\" 2>/dev/null || true",
            "sh", root.imagesDir
        ];
        for (var i = 0; i < root.entries.length; i++)
            if (root.isHistoryImagePath(root.entries[i].imagePath))
                args.push(root.entries[i].imagePath);
        root.pruning = true;
        pruneProc.command = args;
        pruneProc.running = true;
    }

    function send(method, args) {
        ctl.queued += "call " + method + " " + JSON.stringify(args) + "\n";
        if (ctl.connected)
            ctl.flushQueued();
        else
            ctl.connected = true;
    }

    Connections {
        target: Notifs
        enabled: !root.daemonMode
        function onNotificationRecorded(notification) {
            root.recordNotification(notification);
        }
    }

    FileView {
        id: cacheFile
        path: root.cachePath
        blockLoading: true
        atomicWrites: true
        printErrors: false
        onSaved: root.touchCachePermissions()
    }

    // FileView does not create missing parent directories; a fresh fallback
    // profile has no redku/notifications dir yet. Create it owner-only and
    // tighten an existing cache file, then flush the queued first write.
    Process {
        id: mkdirProc
        command: [
            "sh", "-c",
            "umask 077; d=\"$1\"; f=\"$2\"; mkdir -p \"$d\" && chmod 700 \"$d\" && { chmod 600 \"$f\" 2>/dev/null || true; }",
            "sh", root.cacheDir, root.cachePath
        ]
        onExited: {
            root.dirReady = true;
            if (root.pendingCacheWrite !== "") {
                root.writeCacheText(root.pendingCacheWrite);
                root.pendingCacheWrite = "";
            }
        }
    }

    Process {
        id: chmodProc
        command: ["chmod", "600", root.cachePath]
        onExited: {
            if (root.chmodPending) {
                root.chmodPending = false;
                chmodProc.running = true;
            }
        }
    }

    Process {
        id: pruneProc
        command: []
        onExited: {
            root.pruning = false;
            root.pumpImageJobs();
        }
    }

    Process {
        id: imageProc
        property var job: null
        command: []
        onExited: function(exitCode, exitStatus) {
            var job = imageProc.job;
            imageProc.job = null;
            root.imageJobRunning = false;
            var q = root.imageJobs.slice();
            if (q.length > 0)
                q.shift();
            root.imageJobs = q;
            if (job && job.kind === "copy") {
                if (exitCode === 0)
                    root.imageCopySucceeded(job);
                else
                    root.scheduleImageRemove(job.target);
            }
            root.pumpImageJobs();
        }
    }

    Socket {
        id: daemonSub
        property int retryMs: 2000
        path: root.sockPath
        parser: SplitParser { onRead: line => root.applyDaemonFrame(line) }
        Component.onCompleted: if (root.daemonMode) connected = true
        onConnectionStateChanged: {
            if (!root.daemonMode)
                return;
            if (connected) {
                daemonSub.retryMs = 2000;
                write("subscribe notifications\n");
                flush();
            } else {
                daemonSub.retryMs = Math.min(daemonSub.retryMs * 2, 30000);
                retry.restart();
            }
        }
    }

    Timer {
        id: retry
        interval: daemonSub.retryMs
        onTriggered: if (root.daemonMode && !daemonSub.connected) daemonSub.connected = true
    }

    Socket {
        id: ctl
        path: root.sockPath
        property string queued: ""

        function flushQueued() {
            if (queued.length === 0)
                return;
            write(queued);
            flush();
            queued = "";
        }

        onConnectionStateChanged: if (connected) flushQueued()
    }

    Component.onCompleted: {
        if (root.daemonMode) {
            root.loaded = true;
            root.rebuildItems();
        } else {
            root.loadCache();
            mkdirProc.running = true;
            root.pruneOrphanImages();
        }
    }
}
