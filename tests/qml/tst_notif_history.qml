import QtQuick
import QtTest
import shell.services
import notifmocks

Item {
    id: testRoot

    function cachePath() {
        return (MockEnv.env("XDG_CACHE_HOME") || (MockEnv.env("HOME") + "/.cache")) + "/redku/notifications/history.json";
    }

    function makeHistory(daemonMode) {
        Config.styleOwnsNotifications = daemonMode === true;
        var comp = Qt.createComponent(Qt.resolvedUrl("NotifHistory.qml"));
        if (comp.status !== Component.Ready)
            throw new Error("NotifHistory.qml: " + comp.errorString());
        var obj = comp.createObject(testRoot);
        if (obj === null)
            throw new Error("NotifHistory component was not created");
        return obj;
    }

    TestCase {
        id: tc
        name: "NotifHistoryFallback"
        when: windowShown

        property var history: null

        function init() {
            MockFs.reset();
            MockEnv.reset();
            MockProc.reset();
            Notifs.arrivalMs = ({});
            history = makeHistory(false);
        }

        function cleanup() {
            if (history) {
                history.destroy();
                history = null;
            }
            wait(0);
        }

        function notification(id, appName, summary, body, actions) {
            return {
                id: id,
                appName: appName,
                appIcon: "",
                summary: summary,
                body: body,
                actions: actions || [],
                urgency: 1,
                category: "",
                desktopEntry: "",
                expireTimeout: -1,
                transient: false,
                image: "",
                hints: {}
            };
        }

        function test_records_popup_updates_and_survives_restart() {
            var invoked = 0;
            var openAction = {
                identifier: "default",
                text: "Open",
                invoke: function() { invoked = invoked + 1; }
            };
            Notifs.arrivalMs = ({ 7: 1000 });
            Notifs.notificationRecorded(notification(7, "Mail", "Hello", "Body", [openAction]));

            compare(history.items.length, 1);
            compare(history.items[0].appName, "Mail");
            compare(history.items[0].summary, "Hello");
            compare(history.items[0].body, "Body");
            compare(history.items[0].arrivalMs, 1000);
            compare(history.items[0].actions.length, 1);
            compare(history.items[0].actions[0].text, "Open");
            history.items[0].actions[0].invoke();
            compare(invoked, 1);

            // Replacing the same notification id updates in place, no duplicate.
            Notifs.arrivalMs = ({ 7: 2000 });
            Notifs.notificationRecorded(notification(7, "Mail", "Updated", "Body 2", [openAction]));
            compare(history.items.length, 1);
            compare(history.items[0].summary, "Updated");
            compare(history.items[0].body, "Body 2");
            compare(history.items[0].arrivalMs, 2000);

            // A second notification lands newest-first and the cache is
            // flushed immediately, not on shutdown.
            Notifs.arrivalMs = ({ 8: 3000 });
            Notifs.notificationRecorded(notification(8, "Chat", "Second", "", []));
            compare(history.items.length, 2);
            compare(history.items[0].summary, "Second");
            compare(history.items[1].summary, "Updated");
            var saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.version, 1);
            compare(saved.entries.length, 2);
            compare(saved.entries[0].summary, "Second");

            // Restart: a fresh store instance reloads the persisted cache.
            history.destroy();
            history = makeHistory(false);
            compare(history.items.length, 2);
            compare(history.items[0].summary, "Second");
            compare(history.items[1].summary, "Updated");
        }

        function test_dismiss_clear_and_transient_records_persist() {
            Notifs.arrivalMs = ({ 1: 100 });
            Notifs.notificationRecorded(notification(1, "A", "one", "", []));
            var temp = notification(2, "B", "temp", "", []);
            temp.transient = true;
            Notifs.arrivalMs = ({ 2: 200 });
            Notifs.notificationRecorded(temp);
            Notifs.arrivalMs = ({ 3: 300 });
            Notifs.notificationRecorded(notification(3, "C", "three", "", []));
            compare(history.items.length, 3);

            // Dismissing one entry removes only that entry and persists.
            history.dismiss(history.items[0]);
            compare(history.items.length, 2);
            compare(history.items[0].summary, "temp");
            var saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.entries.length, 2);

            // Clear empties the cache and a restart stays empty.
            history.clearAll();
            compare(history.items.length, 0);
            saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.entries.length, 0);
            history.destroy();
            history = makeHistory(false);
            compare(history.items.length, 0);

            // A notification after clear records normally again.
            Notifs.arrivalMs = ({ 4: 400 });
            Notifs.notificationRecorded(notification(4, "D", "fresh", "", []));
            compare(history.items.length, 1);
            compare(history.items[0].summary, "fresh");
        }

        function test_corrupt_cache_degrades_empty_and_overwrites() {
            history.destroy();
            MockFs.write(cachePath(), "{not json");
            history = makeHistory(false);
            compare(history.items.length, 0);
            Notifs.arrivalMs = ({ 1: 500 });
            Notifs.notificationRecorded(notification(1, "A", "recovered", "", []));
            compare(history.items.length, 1);
            var saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.entries.length, 1);
            compare(saved.entries[0].summary, "recovered");
        }

        function test_semantically_corrupt_cache_degrades_to_empty_and_allows_minimal_entries() {
            var badCases = [
                JSON.stringify({ version: 1, nextId: 1, entries: [{}] }),
                JSON.stringify({ version: 1, nextId: "abc", entries: [] }),
                JSON.stringify({ version: 2, nextId: 1, entries: [] }),
                JSON.stringify({ version: 1, nextId: 1, entries: "nope" }),
                JSON.stringify({ version: 1, nextId: 0, entries: [] }),
                JSON.stringify({ version: 1, nextId: 4294967295, entries: [] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 1 },
                    { id: 1, appName: "B", appIcon: "", summary: "t", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 2 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 4294967295, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 1 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1.5, expireTimeout: -1, transient: false, arrivalMs: 1 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: 2147483648, transient: false, arrivalMs: 1 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 1.5 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", appIcon: "", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 1, value: 2147483648 }
                ] }),
                JSON.stringify({ version: 1, nextId: 1, entries: [
                    { id: 1, appName: "A", summary: "s", body: "b", actions: [], urgency: 1, expireTimeout: -1, transient: false, arrivalMs: 1 }
                ] })
            ];
            for (var i = 0; i < badCases.length; i++) {
                history.destroy();
                MockFs.write(cachePath(), badCases[i]);
                history = makeHistory(false);
                compare(history.items.length, 0, "case " + i + " degrades empty");
                compare(history.nextId, 1, "case " + i + " resets ids");
            }

            // A daemon-written cache omits empty optional fields; it still loads.
            history.destroy();
            MockFs.write(cachePath(), JSON.stringify({
                version: 1,
                nextId: 7,
                entries: [{
                    id: 3,
                    appName: "Min",
                    appIcon: "",
                    summary: "Minimal",
                    body: "",
                    actions: [{ key: "open", label: "Open" }],
                    urgency: 1,
                    category: "",
                    desktopEntry: "",
                    expireTimeout: -1,
                    transient: false,
                    arrivalMs: 10
                }]
            }));
            history = makeHistory(false);
            compare(history.items.length, 1);
            compare(history.items[0].summary, "Minimal");
            compare(history.items[0].imagePath, "");
            Notifs.arrivalMs = ({ 4: 20 });
            Notifs.notificationRecorded(notification(4, "Next", "next", "", []));
            compare(history.items.length, 2);
            compare(history.items[0].id, 7, "nextId continues past loaded ids");
        }

        function test_dedup_same_content_and_history_owned_image_copy() {
            var latestInvoked = 0;
            Notifs.arrivalMs = ({ 11: 100 });
            var n1 = notification(11, "Chat", "Ping", "hello", [{
                identifier: "reply", text: "Reply",
                invoke: function() { latestInvoked = 100; }
            }]);
            n1.image = "/tmp/source-shot.png";
            Notifs.notificationRecorded(n1);
            compare(history.items.length, 1);
            var firstId = history.items[0].id;
            verify(history.items[0].imagePath.indexOf("/history-images/notif-") >= 0,
                   "image is copied into history-owned dir: " + history.items[0].imagePath);

            // A new live id with identical app/summary/body updates the row.
            Notifs.arrivalMs = ({ 12: 200 });
            var n2 = notification(12, "Chat", "Ping", "hello", [{
                identifier: "reply", text: "Reply",
                invoke: function() { latestInvoked = 200; }
            }]);
            n2.image = "/tmp/source-shot.png";
            Notifs.notificationRecorded(n2);
            compare(history.items.length, 1, "same-content resend does not duplicate");
            compare(history.items[0].id, firstId);
            compare(history.items[0].arrivalMs, 200);
            history.items[0].actions[0].invoke();
            compare(latestInvoked, 200, "invoke tracks the newest live notification");
            var saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.entries.length, 1);
            verify(saved.entries[0].imagePath.indexOf("/history-images/notif-") >= 0,
                   "saved cache records history image copy");
        }

        function test_daemon_history_frame_populates_store_without_writing_cache() {
            history.destroy();
            MockFs.reset();
            history = makeHistory(true);
            history.applyDaemonFrame(JSON.stringify({
                notifications: [],
                history: [{
                    id: 5,
                    appName: "DaemonApp",
                    appIcon: "",
                    summary: "From daemon",
                    body: "Body",
                    actions: [{ key: "default", label: "Open" }],
                    urgency: 1,
                    category: "",
                    desktopEntry: "",
                    expireTimeout: -1,
                    transient: false,
                    arrivalMs: 5000
                }]
            }));
            compare(history.items.length, 1);
            compare(history.items[0].appName, "DaemonApp");
            compare(history.items[0].summary, "From daemon");
            compare(history.items[0].body, "Body");
            compare(history.items[0].arrivalMs, 5000);
            compare(history.items[0].actions[0].text, "Open");
            compare(history.items[0].actions[0].identifier, "default");
            compare(MockFs.writes, 0, "daemon mode must not write the daemon-owned cache");

            // A malformed history frame leaves the last good list untouched.
            history.applyDaemonFrame(JSON.stringify({ notifications: [], history: [{ id: 0 }] }));
            compare(history.items.length, 1);
            compare(history.items[0].summary, "From daemon");
        }

        function test_near_max_ids_wrap_without_overflow_or_collision() {
            history.destroy();
            MockFs.write(cachePath(), JSON.stringify({
                version: 1,
                nextId: 1,
                entries: [{
                    id: 4294967294, appName: "A", appIcon: "", summary: "edge",
                    body: "", actions: [], urgency: 1, expireTimeout: -1,
                    transient: false, arrivalMs: 1
                }]
            }));
            history = makeHistory(false);
            compare(history.items.length, 1);
            compare(history.items[0].id, 4294967294);
            compare(history.nextId, 1);
            Notifs.arrivalMs = ({ 1: 10 });
            Notifs.notificationRecorded(notification(1, "B", "next", "", []));
            compare(history.items.length, 2);
            compare(history.items[0].id, 1, "allocation starts below the persisted max id");
            Notifs.arrivalMs = ({ 2: 20 });
            Notifs.notificationRecorded(notification(2, "B", "next2", "", []));
            compare(history.items[0].id, 2);
            var saved = JSON.parse(MockFs.read(cachePath()));
            verify(saved.nextId >= 1 && saved.nextId < 4294967295,
                "persisted nextId stays inside the valid u32 range: " + saved.nextId);
        }

        function test_fallback_image_copy_guards_cleanup_and_percent_decoding() {
            var n1 = notification(21, "Chat", "Pic", "", []);
            n1.image = "file:///tmp/my%20shot.png";
            Notifs.arrivalMs = ({ 21: 100 });
            Notifs.notificationRecorded(n1);
            compare(history.items.length, 1);
            var target1 = history.items[0].imagePath;
            verify(target1.indexOf("/history-images/notif-") >= 0,
                "percent-decoded local image copied into history: " + target1);
            var joined = MockProc.joined();
            verify(joined.indexOf("/tmp/my shot.png") >= 0,
                "file:// URI is percent-decoded before copy: " + joined);
            verify(joined.indexOf("stat -Lc %s") >= 0, "regular-file + size precheck present");
            verify(joined.indexOf("33554432") >= 0, "32 MiB copy cap present");
            verify(joined.indexOf("timeout 10") >= 0, "copy timeout present");
            verify(joined.indexOf("mv -f --") >= 0, "atomic temp-to-target move present");

            // Replacing the notification image removes the old owned copy.
            var n2 = notification(21, "Chat", "Pic", "", []);
            n2.image = "/tmp/other.png";
            Notifs.arrivalMs = ({ 21: 200 });
            Notifs.notificationRecorded(n2);
            var target2 = history.items[0].imagePath;
            verify(target2 !== target1, "replacement gets a new owned target: " + target2);
            verify(MockProc.joined().indexOf("rm -f -- " + target1) >= 0,
                "replaced history image is removed: " + MockProc.joined());

            // An icon/URL reference is not a local file and is left untouched.
            var n3 = notification(22, "Chat", "Icon", "", []);
            n3.image = "image://icon/mail";
            Notifs.arrivalMs = ({ 22: 300 });
            Notifs.notificationRecorded(n3);
            compare(history.items[0].imagePath, "image://icon/mail");
            verify(MockProc.joined().indexOf("cp://") < 0
                    && MockProc.joined().indexOf("image://icon/mail") < 0,
                "non-file image URL is not passed to the copy command");

            // Clearing history removes the remaining owned image copy.
            history.clearAll();
            verify(MockProc.joined().indexOf("rm -f -- " + target2) >= 0,
                "clear removes the owned history image: " + MockProc.joined());
        }

        function test_permissions_are_tightened_after_fileview_save() {
            Notifs.arrivalMs = ({ 31: 100 });
            Notifs.notificationRecorded(notification(31, "A", "perm", "", []));
            var cmds = MockProc.commands;
            var sawFileChmod = false;
            var sawDirChmod = false;
            for (var i = 0; i < cmds.length; i++) {
                var joined = cmds[i].join(" ");
                if (cmds[i][0] === "chmod" && cmds[i][1] === "600"
                        && cmds[i][2] === cachePath())
                    sawFileChmod = true;
                if (joined.indexOf("chmod 700") >= 0
                        && joined.indexOf(cachePath().replace(/\/[^/]+$/, "")) >= 0)
                    sawDirChmod = true;
            }
            verify(sawFileChmod, "chmod 600 cache file runs after FileView saved: " + MockProc.joined());
            verify(sawDirChmod, "mkdir process enforces 0700 cache dir: " + MockProc.joined());
        }

        function test_startup_prunes_orphan_images_and_keeps_referenced() {
            history.destroy();
            var kept = MockEnv.env("XDG_CACHE_HOME")
                + "/redku/notifications/history-images/notif-7-1.png";
            MockFs.write(cachePath(), JSON.stringify({
                version: 1,
                nextId: 8,
                entries: [{
                    id: 7, appName: "A", appIcon: "", summary: "kept", body: "",
                    actions: [], urgency: 1, expireTimeout: -1, transient: false,
                    arrivalMs: 1, imagePath: kept
                }]
            }));
            MockProc.reset();
            history = makeHistory(false);
            compare(history.items.length, 1);
            var foundPrune = false;
            for (var i = 0; i < MockProc.commands.length; i++) {
                var cmd = MockProc.commands[i];
                var text = cmd.join(" ");
                if (cmd[0] === "sh" && text.indexOf("notif-*") >= 0
                        && text.indexOf(kept) >= 0)
                    foundPrune = true;
            }
            verify(foundPrune, "startup prune keeps referenced images and removes orphans: "
                + MockProc.joined());
        }

        function test_daemon_mode_never_deletes_daemon_owned_images() {
            history.destroy();
            MockFs.reset();
            MockProc.reset();
            history = makeHistory(true);
            var owned = MockEnv.env("XDG_CACHE_HOME")
                + "/redku/notifications/history-images/notif-5.png";
            history.applyDaemonFrame(JSON.stringify({
                notifications: [],
                history: [{
                    id: 5, appName: "DaemonApp", appIcon: "", summary: "From daemon",
                    body: "Body", actions: [], urgency: 1, category: "",
                    desktopEntry: "", expireTimeout: -1, transient: false,
                    imagePath: owned, arrivalMs: 5000
                }]
            }));
            compare(history.items.length, 1);
            history.dismiss(history.items[0]);
            compare(history.items.length, 0);
            verify(MockProc.joined().indexOf("rm -f -- " + owned) < 0,
                "daemon-mode dismiss must not rm the daemon image: " + MockProc.joined());

            history.applyDaemonFrame(JSON.stringify({
                notifications: [],
                history: [{
                    id: 5, appName: "DaemonApp", appIcon: "", summary: "From daemon",
                    body: "Body", actions: [], urgency: 1, category: "",
                    desktopEntry: "", expireTimeout: -1, transient: false,
                    imagePath: owned, arrivalMs: 5000
                }]
            }));
            history.clearAll();
            compare(history.items.length, 0);
            verify(MockProc.joined().indexOf("rm -f -- " + owned) < 0,
                "daemon-mode clear must not rm the daemon image: " + MockProc.joined());
            compare(MockProc.commands.length, 0, "no local image processes run in daemon mode");
            compare(MockFs.writes, 0, "daemon mode never writes the daemon cache");
        }

        function test_large_next_id_survives_load_allocate_and_restart() {
            history.destroy();
            MockFs.write(cachePath(), JSON.stringify({
                version: 1, nextId: 3000000000, entries: []
            }));
            history = makeHistory(false);
            compare(history.items.length, 0);
            compare(history.nextId, 3000000000, "u32-range nextId is preserved");
            Notifs.arrivalMs = ({ 1: 100 });
            Notifs.notificationRecorded(notification(1, "A", "large-id", "", []));
            compare(history.items.length, 1);
            compare(history.items[0].id, 3000000000, "allocation uses the large persisted nextId");
            var saved = JSON.parse(MockFs.read(cachePath()));
            compare(saved.nextId, 3000000001);
            compare(saved.entries[0].id, 3000000000);
            history.destroy();
            history = makeHistory(false);
            compare(history.items.length, 1, "large-id cache reloads instead of rejecting");
            compare(history.items[0].id, 3000000000);
            compare(history.nextId, 3000000001);
        }

        function test_eviction_drops_queued_copy_jobs_for_evicted_entries() {
            history.destroy();
            history = makeHistory(false);
            history.pruning = true;
            var n1 = notification(1, "Chat", "first", "", []);
            n1.image = "/tmp/a.png";
            Notifs.arrivalMs = ({ 1: 1 });
            Notifs.notificationRecorded(n1);
            var n2 = notification(2, "Chat", "second", "", []);
            n2.image = "/tmp/b.png";
            Notifs.arrivalMs = ({ 2: 2 });
            Notifs.notificationRecorded(n2);
            compare(history.imageJobs.length, 2, "two copies queued while pruning holds the pump");
            for (var i = 0; i < 100; i++) {
                var liveId = 10 + i;
                var arrivals = {};
                arrivals[String(liveId)] = 100 + i;
                Notifs.arrivalMs = arrivals;
                Notifs.notificationRecorded(notification(liveId, "Chat", "filler-" + i, "", []));
            }
            compare(history.items.length, 100);
            var evictedStillPresent = false;
            for (var j = 0; j < history.items.length; j++)
                if (history.items[j].summary === "first" || history.items[j].summary === "second")
                    evictedStillPresent = true;
            verify(!evictedStillPresent, "oldest two entries were evicted");
            compare(history.imageJobs.length, 0,
                "queued copy jobs for evicted entries are dropped");
            history.pruning = false;
        }
    }
}
