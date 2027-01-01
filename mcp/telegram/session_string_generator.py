#!/usr/bin/env python3
"""Enroll a Telegram user account in a local encrypted profile."""

import argparse
import asyncio
import getpass
import io
import sys
from datetime import datetime, timezone
from typing import Awaitable, Protocol

from telethon import errors
from telethon.sessions import StringSession
from telethon import TelegramClient
from telegram_mcp.client_identity import client_identity_kwargs
from telegram_mcp.install_guard import UnsafeInstallationError, assert_safe_distribution
from telegram_mcp.session_store import (
    Profile,
    ProfileMissing,
    State,
    StoreError,
    import_profile,
    read_profile,
    valid_name,
)


class ExpiringToken(Protocol):
    @property
    def expires(self) -> datetime: ...


class QRToken(ExpiringToken, Protocol):
    @property
    def url(self) -> str: ...

    async def wait(self, timeout: float) -> object: ...

    async def recreate(self) -> None: ...


class SignInClient(Protocol):
    async def sign_in(
        self,
        phone: str = "",
        code: str = "",
        *,
        password: str = "",
    ) -> object: ...

    def disconnect(self) -> Awaitable[None]: ...


class QRClient(SignInClient, Protocol):
    async def qr_login(self) -> QRToken: ...


class PhoneClient(SignInClient, Protocol):
    async def send_code_request(self, phone: str) -> object: ...


# How many times the QR code is regenerated after expiry before giving up.
_QR_MAX_REFRESHES = 10


def _parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog=None if argv is None else "telegram-mcp login",
        description="Log in to Telegram and save the login as an encrypted profile.",
    )
    parser.add_argument("--profile", default="default", help="Profile name to save.")
    login_group = parser.add_mutually_exclusive_group()
    login_group.add_argument(
        "--qr",
        action="store_true",
        help="Use Telegram QR login without prompting for a login method.",
    )
    login_group.add_argument(
        "--phone",
        action="store_true",
        help="Use phone number + verification code login without prompting for a login method.",
    )
    return parser.parse_args(argv)


def _check_installation() -> None:
    try:
        assert_safe_distribution()
    except UnsafeInstallationError as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(1)


def _render_qr(qr: QRToken) -> None:
    import qrcode

    print("\n----- QR Code Login -----\n")

    qr_obj = qrcode.QRCode(border=1)
    qr_obj.add_data(qr.url)
    qr_obj.make(fit=True)
    f = io.StringIO()
    qr_obj.print_ascii(out=f, invert=True)
    print(f.getvalue())

    print("Scan the QR code above with your Telegram app:")
    print("  Open Telegram > Settings > Devices > Link Desktop Device\n")
    print(f"Expires at: {qr.expires.strftime('%H:%M:%S')}")
    print("Waiting for you to scan...")


def _seconds_until_expiry(qr: ExpiringToken) -> float:
    """Seconds left before this QR token expires, with a small safety margin."""
    expires = qr.expires
    if expires.tzinfo is None:
        expires = expires.replace(tzinfo=timezone.utc)
    remaining = (expires - datetime.now(timezone.utc)).total_seconds()
    return max(1.0, remaining - 1.0)


async def _qr_login(client: QRClient) -> None:
    qr = await client.qr_login()
    _render_qr(qr)

    for _ in range(_QR_MAX_REFRESHES):
        try:
            await qr.wait(timeout=_seconds_until_expiry(qr))
            return
        except asyncio.TimeoutError:
            await qr.recreate()
            print("\nQR code expired, here is a fresh one.")
            _render_qr(qr)
        except errors.SessionPasswordNeededError:
            pw = getpass.getpass(
                "\nTwo-factor authentication enabled. Please enter your password: "
            )
            await client.sign_in(password=pw)
            return

    print("\nQR code expired too many times. Please run the generator again.")
    await client.disconnect()
    sys.exit(1)


async def _phone_login(client: PhoneClient) -> None:
    phone = input("Phone number: ")

    try:
        await client.send_code_request(phone)
    except errors.FloodWaitError as e:
        print(f"\nFlood wait error; you must wait {e.seconds} seconds before trying again.")
        await client.disconnect()
        sys.exit(1)
    except errors.PhoneNumberInvalidError:
        print("\nThe phone number is invalid.")
        await client.disconnect()
        sys.exit(1)
    except Exception:
        print("\nCould not send the verification code.")
        await client.disconnect()
        sys.exit(1)

    code = getpass.getpass("Verification code: ")
    try:
        await client.sign_in(phone, code)
    except errors.SessionPasswordNeededError:
        pw = getpass.getpass("Two-factor authentication enabled. Please enter your password: ")
        await client.sign_in(password=pw)


def _check_storage(profile_name: str) -> State:
    """Fail before sign-in if the encrypted store can't take the new login."""
    try:
        state = State.discover()
        try:
            read_profile(state, profile_name)
        except ProfileMissing:
            pass
        return state
    except OSError as error:
        raise StoreError(
            f"Telegram MCP could not use its state directory ({type(error).__name__})"
        ) from None


def main() -> None:
    asyncio.run(enroll())


async def enroll(argv: list[str] | None = None) -> str:
    """Log in interactively, save the encrypted profile and return its name."""
    args = _parse_args(argv)
    _check_installation()

    if not sys.stdin.isatty() or not sys.stderr.isatty():
        raise SystemExit("Run Telegram setup in a private terminal")
    try:
        profile_name = valid_name(args.profile)
        state = _check_storage(profile_name)
    except StoreError as exc:
        raise SystemExit(str(exc)) from None
    try:
        api_id = int(input("Telegram API ID from my.telegram.org/apps: ").strip())
        api_hash = getpass.getpass("Telegram API hash: ").strip()
    except (EOFError, ValueError):
        raise SystemExit("Enter a valid Telegram API ID and hash") from None
    if (
        not 0 < api_id < 2**31
        or len(api_hash) != 32
        or not all(character in "0123456789abcdefABCDEF" for character in api_hash)
    ):
        raise SystemExit("Enter a valid Telegram API ID and hash")

    if args.qr:
        method = "1"
    elif args.phone:
        method = "2"
    else:
        print("\nChoose login method:")
        print("  1) QR code login (recommended -- scan from your Telegram app)")
        print("  2) Phone number + verification code")
        method = input("\nEnter 1 or 2 [default: 1]: ").strip() or "1"

    session = StringSession()
    try:
        client = TelegramClient(session, api_id, api_hash, **client_identity_kwargs())
        try:
            await client.connect()
            if not await client.is_user_authorized():
                if method == "1":
                    await _qr_login(client)
                else:
                    await _phone_login(client)
            user = await client.get_me()
            user_id = getattr(user, "id", None)
            if not isinstance(user_id, int) or getattr(user, "bot", True):
                raise ValueError("Expected a Telegram user")
            profile = Profile.parse(
                Profile(api_id, api_hash, StringSession.save(session), user_id).encoded()
            )
        finally:
            await client.disconnect()
        await import_profile(state, profile_name, profile)
    except StoreError as exc:
        raise SystemExit(str(exc)) from None
    except Exception:
        raise SystemExit("Telegram setup could not verify and save the profile") from None
    print("Telegram profile verified and saved encrypted.")
    return profile_name


if __name__ == "__main__":
    main()
