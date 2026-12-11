import json
import os
import shutil
import socket
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src"))
os.environ.setdefault("HERDR_TALK_LANG", "en")

from core import noise  # noqa: E402
from core import store  # noqa: E402
from extend import talk  # noqa: E402


def make_chat(name="Me", plaintext=False):
    public, secret = noise.generate_keypair()
    return talk.Chat({"id": store.peer_id(public), "name": name, "port": 1, "key": public, "secret": secret}, plaintext=plaintext)


def wait_code(chat, key, seconds=5):
    """The code chat shows for the peer with this key, once the reveal exchange has run (a real loopback exchange)."""
    deadline = time.time() + seconds
    while chat.sas_for(key) is None and time.time() < deadline:
        time.sleep(0.02)
    code = chat.sas_for(key)
    assert code is not None, "the reveal exchange did not finish"
    return code


def announce(chat, peer, ip, **changes):
    """Feed one announcement of `peer` (a Chat, or a dict of fields) into chat the way the UDP listener does."""
    me = peer.me if isinstance(peer, talk.Chat) else peer
    info = {"app": talk.APP, "id": me["id"], "name": me["name"], "port": me["port"]}
    if me.get("key") is not None:
        info["key"] = store.to_hex(me["key"])
    if me.get("commits"):
        info["commits"] = dict(me["commits"])
    info.update(changes)
    info = {k: v for k, v in info.items() if v is not None}
    packet = json.dumps(info).encode("utf-8")

    class Sock:
        def recvfrom(self, _size):
            if not Sock.sent:
                Sock.sent = True
                return packet, (ip, 1)
            talk.STOP.set()
            raise OSError("closed")

        sent = False

    talk.STOP.clear()
    talk._listen_loop(Sock(), chat)
    talk.STOP.clear()


class Base(unittest.TestCase):
    def setUp(self):
        talk.STOP.clear()
        self.lines = []
        self.saved = talk.Chat.on_event
        talk.Chat.on_event = staticmethod(lambda event: self.lines.extend(talk.event_texts(event)))
        self.dir = tempfile.mkdtemp(prefix="herdr-talk-enc-")

    def tearDown(self):
        talk.Chat.on_event = staticmethod(self.saved)
        talk.STOP.clear()
        shutil.rmtree(self.dir, ignore_errors=True)


class StoreTest(Base):
    def test_identity_is_made_once_and_read_back(self):
        first = store.load_or_create_identity(self.dir)
        self.assertEqual(store.load_or_create_identity(self.dir), first)
        self.assertEqual(noise.public_key(first[1]), first[0])
        with open(os.path.join(self.dir, "identity.json"), encoding="utf-8") as f:
            self.assertEqual(set(json.load(f)), {"public", "secret"})

    def test_damaged_identity_is_an_error_not_a_new_key(self):
        with open(os.path.join(self.dir, "identity.json"), "w", encoding="utf-8") as f:
            f.write('{"public": "zz", "secret": "00"}')
        with self.assertRaises(ValueError):
            store.load_or_create_identity(self.dir)

    def test_trusted_round_trip_in_the_rust_format(self):
        peer = {"name": "Bob 밥", "key": bytes([9]) * 32, "ip": "10.0.0.2"}
        store.write_trusted(self.dir, [peer])
        with open(os.path.join(self.dir, "trusted.json"), encoding="utf-8") as f:
            self.assertEqual(json.load(f), [{"name": "Bob 밥", "key": "09" * 32, "ip": "10.0.0.2"}])
        self.assertEqual(store.read_trusted(self.dir), [peer])

    def test_sas_and_commit_match_the_rust_vectors(self):
        # The same values as rust/crates/talk-core store.rs (sas_and_commit_match_the_python_reference).
        self.assertEqual(store.commit(bytes([1]) * 32, bytes([2]) * 32).hex(), "8d02d5ba2bcdc8c3392ffda99d1a66c4eede8c57cc4443c7d0fc00d5f39d7b59")
        self.assertEqual(store.sas_code(bytes([1]) * 32, bytes([2]) * 32, bytes([3]) * 32, bytes([4]) * 32), "56324468")
        self.assertEqual(store.sas_code(bytes([3]) * 32, bytes([4]) * 32, bytes([1]) * 32, bytes([2]) * 32), "56324468")
        with open(os.path.join(os.path.dirname(__file__), "..", "..", "mobile", "test-vectors", "relay.json"), encoding="utf-8") as handle:
            mobile = json.load(handle)["outputs"]
        code = store.sas_code(bytes.fromhex(mobile["initiatorPublic"]), bytes([0x11]) * 32, bytes.fromhex(mobile["responderPublic"]), bytes([0x22]) * 32)
        self.assertEqual(code, "55024010")

    def test_ids_and_codes(self):
        key = bytes(range(32))
        self.assertEqual(store.peer_id(key), "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd")
        a, b = bytes([3]) * 32, bytes([4]) * 32
        code = store.fingerprint(a, b)
        self.assertEqual(code, store.fingerprint(b, a))
        self.assertRegex(code, r"^[0-9A-Z]{8}$")
        self.assertEqual(store.normalize_code(f" {code.upper()} "), store.normalize_code(code))

    def test_plaintext_follows_config_json(self):
        saved = os.environ.get("HERDR_PLUGIN_CONFIG_DIR")
        try:
            os.environ["HERDR_PLUGIN_CONFIG_DIR"] = self.dir
            self.assertFalse(store.plaintext_allowed())
            with open(os.path.join(self.dir, "config.json"), "w", encoding="utf-8") as f:
                f.write('{"plaintext": true}')
            self.assertTrue(store.plaintext_allowed())
        finally:
            if saved is None:
                os.environ.pop("HERDR_PLUGIN_CONFIG_DIR", None)
            else:
                os.environ["HERDR_PLUGIN_CONFIG_DIR"] = saved


class AnnouncementTest(Base):
    def test_forged_key_is_refused(self):
        me, other = make_chat(), make_chat("Eve")
        victim_id = store.peer_id(noise.generate_keypair()[0])
        announce(me, other, "10.0.0.5", id=victim_id)  # Eve's key does not hash to this id
        self.assertEqual(me.peers, {})

    def test_stripping_the_key_to_force_plain_text_is_refused(self):
        me, other = make_chat(), make_chat("Bob")
        announce(me, other, "10.0.0.5", key=None)
        self.assertEqual(me.peers, {})

    def test_a_plain_peer_is_kept_without_a_key(self):
        me = make_chat()
        announce(me, {"id": "old-python", "name": "Old", "port": 5}, "10.0.0.5")
        (peer,) = me.peers.values()
        self.assertIsNone(peer["key"])
        self.assertEqual(me.link_of(peer), "plain")

    def test_an_announce_alone_shows_no_code(self):
        # The code needs both nonces (the reveal exchange). An announce only pins the peer's commitment for us.
        mine, theirs = make_chat("A"), make_chat("B")
        theirs.my_nonce_for(mine.me["key"])
        announce(mine, theirs, "10.0.0.5")
        self.assertEqual(mine.commits[theirs.me["key"]], store.commit(theirs.me["key"], theirs.my_nonce_for(mine.me["key"])))
        self.assertIsNone(mine.sas_for(theirs.me["key"]))
        self.assertFalse(any("code" in line or "fingerprint" in line for line in self.lines), self.lines)

    def test_the_code_is_on_its_own_indented_row(self):
        mine = make_chat("A")
        theirs = make_chat("B")
        key = theirs.me["key"]
        mine.my_nonce_for(key)
        mine.reveals[key] = bytes(32)
        mine.peers["x"] = {"id": theirs.me["id"], "name": "B", "ip": "10.0.0.2", "port": 1, "seen": time.time(), "key": key}
        talk.show_code(mine, key)
        self.assertEqual(len(self.lines), 3, self.lines)
        self.assertTrue(self.lines[1].startswith("  "), self.lines[1])
        self.assertIn(mine.sas_for(key), self.lines[1])
        self.assertTrue(self.lines[2].startswith("  ") and mine.sas_for(key) not in self.lines[2], self.lines[2])
        self.assertFalse(any(talk.store.fingerprint(mine.me["key"], key) in line for line in self.lines), "no key fingerprint row")

    def test_an_old_version_is_named_once_and_a_first_contact_is_silent(self):
        mine = make_chat("A")
        old = make_chat("Old")
        old_info = {"id": old.me["id"], "name": "Old", "port": 5, "key": old.me["key"]}  # no commits key at all
        announce(mine, old_info, "10.0.0.8")
        announce(mine, old_info, "10.0.0.8")
        self.assertEqual(len([line for line in self.lines if line == talk.t("peer.old_version", name="Old", ip="10.0.0.8")]), 1, self.lines)
        self.lines.clear()
        mine.peers.clear()  # LAN is 1:1: the new peer is only admitted when the old one is gone
        new = make_chat("New")
        first = {"id": new.me["id"], "name": "New", "port": 6, "key": new.me["key"], "commits": {"00" * 32: "11" * 32}}
        announce(mine, first, "10.0.0.9")
        self.assertEqual([line for line in self.lines if "joined" not in line], [], "a first contact with no commitment for this PC is silent")
        self.assertIn(new.me["id"], [info["id"] for info in mine.peers.values()])

    def test_a_changed_commitment_is_refused_with_one_warning(self):
        mine, theirs = make_chat("A"), make_chat("B")
        theirs.my_nonce_for(mine.me["key"])
        announce(mine, theirs, "10.0.0.5")
        pinned = mine.commits[theirs.me["key"]]
        theirs.me["commits"][store.to_hex(mine.me["key"])] = store.to_hex(bytes(32))  # another commitment for us
        announce(mine, theirs, "10.0.0.5")
        announce(mine, theirs, "10.0.0.5")
        self.assertEqual(mine.commits[theirs.me["key"]], pinned, "the first commitment stays")
        self.assertEqual(len([line for line in self.lines if "key" in line.lower()]), 1, self.lines)
        self.assertEqual(len(mine.peers), 1, "the first entry stays and the changed commitment adds none")

    def test_a_reveal_needs_a_commitment_from_the_sender(self):
        mine, theirs = make_chat("A"), make_chat("B")
        with self.assertRaises(ValueError):
            talk.read_reveal(mine, theirs.me["key"], talk.reveal_message(theirs, mine.me["key"]))

    def test_own_key_is_taken_only_from_this_pc(self):
        me = make_chat()
        twin = {"id": me.me["id"], "name": "Pane2", "port": 2, "key": me.me["key"]}
        announce(me, twin, "203.0.113.7")
        self.assertEqual(me.peers, {})
        announce(me, twin, "127.0.0.1")
        self.assertEqual([peer["name"] for peer in me.peers.values()], ["Pane2"])
        self.assertEqual(me.link_of(next(iter(me.peers.values()))), "encrypted")

    def test_a_new_key_from_a_trusted_address_is_a_changed_key(self):
        me, old, new = make_chat(), make_chat("Bob"), make_chat("Bob")
        me.trusted.append({"name": "Bob", "key": old.me["key"], "ip": "10.0.0.5"})
        announce(me, new, "10.0.0.5")
        self.assertIn(talk.t("peer.key_changed", name="Bob", ip="10.0.0.5"), self.lines)
        self.assertFalse(me.trusts(new.me["key"]))

    def test_another_identity_beside_a_live_trusted_one_is_not_a_changed_key(self):
        me, bob, other = make_chat(), make_chat("Bob"), make_chat("Zed")
        me.trusted.append({"name": "Bob", "key": bob.me["key"], "ip": "10.0.0.5"})
        announce(me, bob, "10.0.0.5")
        announce(me, other, "10.0.0.5")
        self.assertNotIn(talk.t("peer.key_changed", name="Zed", ip="10.0.0.5"), self.lines)
        self.assertFalse(me.trusts(other.me["key"]))

    def test_a_trusted_key_keeps_the_name_the_user_verified(self):
        me, bob = make_chat(), make_chat("Bob")
        me.trusted.append({"name": "Robert", "key": bob.me["key"], "ip": "10.0.0.5"})
        announce(me, bob, "10.0.0.5")
        self.assertEqual([peer["name"] for peer in me.peers.values()], ["Robert"])

    def test_a_peer_without_a_verified_key_cannot_take_my_name(self):
        me = make_chat("Same")
        me.me["id"] = "f" * 64
        announce(me, {"id": "a-keyless-id", "name": "Same", "port": 5}, "10.0.0.5")
        self.assertEqual(me.me["name"], "Same")


class ExchangeTest(Base):
    """Two chats on loopback, real sockets: A sends, B's receive loop answers."""

    def pair(self, a_trusts_b=True, b_trusts_a=True, plaintext=False):
        self.a, self.b = make_chat("A", plaintext), make_chat("B", plaintext)
        self.servers = []
        for chat in (self.a, self.b):
            server = socket.socket()
            server.bind(("127.0.0.1", 0))
            server.listen()
            chat.me["port"] = server.getsockname()[1]
            threading.Thread(target=talk.receive_messages, args=(server, chat), daemon=True).start()
            self.servers.append(server)
        # Three rounds, as three announce cycles: each side learns the other's nonce commitment, then pins it.
        announce(self.a, self.b, "127.0.0.1")
        announce(self.b, self.a, "127.0.0.1")
        announce(self.a, self.b, "127.0.0.1")
        if a_trusts_b:
            self.a.trusted.append({"name": "B", "key": self.b.me["key"], "ip": "127.0.0.1"})
        if b_trusts_a:
            self.b.trusted.append({"name": "A", "key": self.a.me["key"], "ip": "127.0.0.1"})
        self.lines.clear()

    def tearDown(self):
        talk.STOP.set()
        for server in getattr(self, "servers", []):
            server.close()
        super().tearDown()

    def peer(self, chat):
        return next(iter(chat.peers.values()))

    def wait_for(self, count):
        deadline = time.time() + 5
        while len(self.lines) < count and time.time() < deadline:
            time.sleep(0.02)

    def test_verified_peers_exchange_an_encrypted_message(self):
        self.pair()
        talk.send_to(self.peer(self.a), self.a.me, "안녕 암호화")
        self.wait_for(1)
        self.assertEqual(self.lines, ["A > 안녕 암호화"])

    def test_what_goes_on_the_wire_is_not_plain(self):
        self.pair()
        seen = []
        original = socket.socket.sendall
        try:
            socket.socket.sendall = lambda sock, data, *rest: (seen.append(bytes(data)), original(sock, data, *rest))[1]
            talk.send_to(self.peer(self.a), self.a.me, "secret-text")
        finally:
            socket.socket.sendall = original
        self.wait_for(1)
        self.assertTrue(seen)
        self.assertFalse(any(b"secret-text" in chunk for chunk in seen))

    def test_a_second_different_reveal_from_a_peer_is_refused(self):
        self.pair(a_trusts_b=False, b_trusts_a=False)
        wait_code(self.a, self.b.me["key"])
        wait_code(self.b, self.a.me["key"])
        self.b.reveals[self.a.me["key"]] = bytes(32)  # the first reveal B kept, now different from what A reveals
        self.lines.clear()
        with self.assertRaises((OSError, ValueError)):
            talk.exchange_reveal(self.a, "127.0.0.1", self.b.me["port"], self.b.me["key"])
        self.assertEqual(len([line for line in self.lines if line == talk.t("trust.wrong_code", name="A")]), 1, self.lines)

    def test_an_unverified_sender_message_is_never_shown(self):
        # B answers only the reveal of an unverified sender (its commitment is known). A chat message is refused.
        self.pair(b_trusts_a=False)
        try:
            talk.send_to(self.peer(self.a), self.a.me, "let me in")
        except OSError:
            pass
        time.sleep(0.2)
        self.assertFalse(any("let me in" in line for line in self.lines), self.lines)

    def test_plain_text_is_dropped_unless_turned_on(self):
        self.pair()
        legacy = {"ip": "127.0.0.1", "port": self.b.me["port"], "key": None}
        talk.send_to(legacy, {"id": "old", "name": "Old"}, "plain hello")
        time.sleep(0.3)
        self.assertEqual(self.lines, [])
        self.b.plaintext = True
        talk.send_to(legacy, {"id": "old", "name": "Old"}, "plain hello")
        self.wait_for(1)
        self.assertEqual(self.lines, ["Old (plain text) > plain hello"])

    def test_a_key_derived_id_cannot_pass_as_plain(self):
        self.pair(plaintext=True)
        legacy = {"ip": "127.0.0.1", "port": self.b.me["port"], "key": None}
        talk.send_to(legacy, {"id": self.a.me["id"], "name": "A"}, "I am A")  # A's id, no key
        time.sleep(0.3)
        self.assertEqual(self.lines, [])

    def test_message_id_must_match_the_handshake_key(self):
        self.pair()
        data = json.dumps({"app": talk.APP, "id": store.peer_id(b"x" * 32), "from": "A", "text": "spoof"}).encode()
        talk.deliver(data, self.a.me["key"], self.b)
        self.assertEqual(self.lines, [])

    def test_send_goes_by_link_and_says_why_it_skips(self):
        self.pair(b_trusts_a=True, a_trusts_b=False)
        self.a.handle("hello")
        self.assertEqual(self.lines, [talk.t("peer.unverified", name="B")])
        self.lines.clear()
        self.a.peers.clear()
        announce(self.a, {"id": "old", "name": "Old", "port": 9}, "127.0.0.1")
        self.lines.clear()
        self.a.handle("hello")
        self.assertEqual(self.lines, [talk.t("peer.plain_off", name="Old")])

    def test_trust_command_saves_and_then_the_message_flows(self):
        self.pair(a_trusts_b=False, b_trusts_a=False)
        self.b.state_dir = self.dir
        code = wait_code(self.b, self.a.me["key"])
        self.b.handle("/join 0000-0000")
        self.assertIn(talk.t("trust.none", code="00000000"), self.lines)
        self.b.handle(f"/join {code.upper()}")
        self.assertIn(talk.t("trust.done", name="A", ip="127.0.0.1"), self.lines)
        self.assertEqual(store.read_trusted(self.dir)[0]["key"], self.a.me["key"])
        self.assertEqual(self.b.link_of(self.peer(self.b)), "encrypted")
        self.lines.clear()
        self.a.trusted.append({"name": "B", "key": self.b.me["key"], "ip": "127.0.0.1"})
        talk.send_to(self.peer(self.a), self.a.me, "now it works")
        self.wait_for(1)
        self.assertEqual(self.lines, ["A > now it works"])

    def test_three_waiting_peers_get_unique_numbers_that_stay_after_one_is_trusted(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        keys = [bytes([i]) * 32 for i in (1, 2, 3)]
        self.assertEqual([chat.waiting_number(key) for key in keys], [1, 2, 3])
        self.assertEqual(chat.waiting_number(keys[0]), 1, "the same peer keeps its number")
        chat.numbers.pop(keys[1])  # the second is trusted
        self.assertEqual(chat.waiting_number(keys[0]), 1)
        self.assertEqual(chat.waiting_number(keys[2]), 3, "the third keeps 3, it is not moved to 2")
        self.assertEqual(chat.waiting_number(bytes([9]) * 32), 4, "a new peer gets the next number, never a reused one")

    def test_a_waiting_peer_is_numbered_and_trusted_by_its_number(self):
        self.pair(a_trusts_b=False, b_trusts_a=False)
        self.b.state_dir = self.dir
        wait_code(self.b, self.a.me["key"])
        self.assertTrue(any(line.startswith("[1] A ") for line in self.lines), self.lines)
        self.b.handle("/join 2")
        self.assertIn(talk.t("trust.no_number", n="2"), self.lines)
        self.b.handle("/join 1")
        self.assertIn(talk.t("trust.done", name="A", ip="127.0.0.1"), self.lines)
        self.assertEqual(self.b.link_of(self.peer(self.b)), "encrypted")
        self.b.handle("/join 1")  # a trusted peer leaves the waiting list, so its number is gone
        self.assertIn(talk.t("trust.no_number", n="1"), self.lines)

    def test_trust_refuses_two_different_keys_with_one_code(self):
        me = make_chat()
        code = "ABCD-1234"
        k1, k2 = bytes([1]) * 32, bytes([2]) * 32
        original = store.sas_code
        try:
            store.sas_code = lambda *args: code
            for key in (k1, k2):
                me.peers[key.hex()] = {"id": store.peer_id(key), "name": "X", "ip": "10.0.0.9", "port": 1, "seen": time.time(), "key": key}
                me.reveals[key] = bytes(32)
                me.my_nonce_for(key)
            me.handle("/join abcd1234")
        finally:
            store.sas_code = original
        self.assertIn(talk.t("trust.ambiguous", code="ABCD1234"), self.lines)
        self.assertEqual(me.trusted, [])


class JoinLimitTests(unittest.TestCase):
    def test_a_peer_not_joined_in_time_is_kicked_and_a_joined_one_is_not(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        key, joined = bytes([9]) * 32, bytes([8]) * 32
        for pk in (key, joined):
            chat.peers[pk.hex()] = {"id": store.peer_id(pk), "name": "X", "ip": "10.0.0.2", "port": 1, "seen": time.time(), "key": pk}
        chat.waiting_since[key] = time.time() - talk.JOIN_LIMIT_SECONDS
        chat.waiting_since[joined] = time.time() - talk.JOIN_LIMIT_SECONDS
        chat.trusted.append({"name": "Y", "key": joined, "ip": "10.0.0.2"})
        self.assertEqual([info["key"] for info in chat.fresh_peers().values()], [joined], "the kicked peer is not listed")
        self.assertIn(key, chat.kicked)
        self.assertNotIn(joined, chat.kicked)


class PeerCapTests(unittest.TestCase):
    """Only verified people count toward MAX_PEERS (this PC included); an unverified peer takes no place."""

    def _announce(self, chat, key, index):
        info = {"id": store.peer_id(key), "name": f"P{index}", "port": 9, "key": store.to_hex(key)}
        return talk.remember_peer(chat, info, f"10.0.0.{index + 2}")

    def _verified(self, chat, index):
        key = bytes([index + 1]) * 32
        chat.trusted.append({"name": f"T{index}", "key": key, "ip": f"10.0.0.{index + 2}"})
        return key

    def test_nine_verified_others_then_the_tenth_is_ignored(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        keys = [self._verified(chat, index) for index in range(talk.MAX_PEERS)]
        for index in range(talk.MAX_PEERS - 1):
            self.assertIsNotNone(self._announce(chat, keys[index], index))
        self.assertIsNone(self._announce(chat, keys[talk.MAX_PEERS - 1], talk.MAX_PEERS - 1), "the tenth other is ignored")
        self.assertIsNotNone(self._announce(chat, keys[0], 0), "a known peer still passes")

    def test_ten_others_in_all_then_the_eleventh_is_ignored_even_unverified(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        keys = [bytes([100 + index]) * 32 for index in range(talk.MAX_TOTAL_PEERS + 1)]
        for index in range(talk.MAX_TOTAL_PEERS):
            self.assertIsNotNone(self._announce(chat, keys[index], index), "the first ten are accepted")
        self.assertIsNone(self._announce(chat, keys[talk.MAX_TOTAL_PEERS], talk.MAX_TOTAL_PEERS), "the eleventh is ignored")
        self.assertIsNotNone(self._announce(chat, keys[0], 0), "a known peer still passes")

    def test_a_verified_peer_still_gets_in_when_unverified_ones_fill_the_total(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        for index in range(talk.MAX_TOTAL_PEERS):
            self.assertIsNotNone(self._announce(chat, bytes([100 + index]) * 32, 50 + index))
        verified = self._verified(chat, 0)
        self.assertIsNotNone(self._announce(chat, verified, 0), "a trusted peer is not shut out by the total cap")
        self.assertIsNone(self._announce(chat, bytes([200]) * 32, 99), "an unverified newcomer still is")

    def test_unverified_peers_do_not_take_a_place(self):
        chat = talk.Chat({"id": "me", "name": "Me", "port": 1})
        keys = [self._verified(chat, index) for index in range(talk.MAX_PEERS - 2)]
        for index in range(talk.MAX_PEERS - 2):
            self.assertIsNotNone(self._announce(chat, keys[index], index))
        for index in range(1):  # unverified: not in the trust list (more would hit the all-peers cap)
            self.assertIsNotNone(self._announce(chat, bytes([100 + index]) * 32, 50 + index), "unverified peers are not counted")
        last = self._verified(chat, talk.MAX_PEERS - 2)
        self.assertIsNotNone(self._announce(chat, last, talk.MAX_PEERS - 2), "the ninth verified other still fits")


class SasOrderTest(Base):
    """SAS order (todo 249, items 3 and 4). A commitment goes out in an announce before any reveal, and a reveal that fails
    keeps the nonce it was committed with: the peer pins the first commitment it sees for us, so a new nonce would be refused."""

    def test_a_failed_reveal_keeps_the_nonce_that_was_committed(self):
        mine, theirs = make_chat("A"), make_chat("B")
        theirs.my_nonce_for(mine.me["key"])
        announce(mine, theirs, "10.0.0.5")
        committed = mine.my_nonce_for(theirs.me["key"])
        announced = dict(mine.me["commits"])
        closed = socket.socket()
        closed.bind(("127.0.0.1", 0))
        port = closed.getsockname()[1]
        closed.close()  # nothing listens here, so the reveal exchange fails
        with self.assertRaises(OSError):
            talk.exchange_reveal(mine, "127.0.0.1", port, theirs.me["key"])
        self.assertEqual(mine.my_nonce_for(theirs.me["key"]), committed, "the same nonce is kept for the retry")
        self.assertEqual(mine.me["commits"], announced, "the announced commitment does not change")

    def test_the_reveal_carries_the_nonce_whose_commitment_was_announced(self):
        mine, theirs = make_chat("A"), make_chat("B")
        message = json.loads(talk.reveal_message(mine, theirs.me["key"]).decode("utf-8"))
        nonce = store.from_hex(message["nonce"])
        self.assertEqual(mine.me["commits"][store.to_hex(theirs.me["key"])], store.to_hex(store.commit(mine.me["key"], nonce)))

    def test_no_reveal_starts_before_the_peer_commits_to_this_pc(self):
        mine, theirs, third = make_chat("A"), make_chat("B"), make_chat("C")
        theirs.my_nonce_for(third.me["key"])  # theirs commits to someone else only
        announce(mine, theirs, "10.0.0.5")
        self.assertEqual(mine.revealing, set())
        self.assertNotIn(theirs.me["key"], mine.commits)

    def test_a_reveal_that_does_not_match_the_announced_commitment_is_refused(self):
        mine, theirs = make_chat("A"), make_chat("B")
        theirs.my_nonce_for(mine.me["key"])
        announce(mine, theirs, "10.0.0.5")
        chosen_later = os.urandom(32)  # a nonce picked after seeing the commitment does not match it
        reveal = json.dumps({"app": talk.APP, "type": "reveal", "pk": store.to_hex(theirs.me["key"]), "nonce": store.to_hex(chosen_later)}).encode("utf-8")
        with self.assertRaises(ValueError):
            talk.read_reveal(mine, theirs.me["key"], reveal)


if __name__ == "__main__":
    unittest.main()
