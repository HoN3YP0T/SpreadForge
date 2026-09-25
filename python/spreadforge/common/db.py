"""Postgres engine/session helpers for the cold path.

Uses SQLAlchemy Core (not the ORM) deliberately: the cold path's job is
bulk reads for analytics/backtesting (pandas.read_sql) and simple inserts
for trades/fills/opportunities - a full ORM layer would add indirection
without buying anything here.
"""

from __future__ import annotations

from contextlib import contextmanager
from typing import Iterator

from sqlalchemy import create_engine
from sqlalchemy.engine import Engine
from sqlalchemy.orm import Session

from spreadforge.common.config import Settings


def normalize_database_url(url: str) -> str:
    """Pin the driver this project actually depends on (psycopg2).

    SQLAlchemy 2.1 changed the default driver for a bare ``postgresql://``
    URL from psycopg2 to psycopg (v3), which isn't installed - so with the
    unpinned ``SQLAlchemy>=2.0`` dependency a fresh install failed every
    database call with ``ModuleNotFoundError: psycopg``. ``postgres://``
    (a common alias SQLAlchemy doesn't accept at all) is normalized too. An
    explicit ``postgresql+<driver>://`` is left alone.
    """
    for prefix in ("postgresql://", "postgres://"):
        if url.startswith(prefix):
            return "postgresql+psycopg2://" + url[len(prefix):]
    return url


def make_engine(settings: Settings | None = None) -> Engine:
    settings = settings or Settings.from_env()
    return create_engine(normalize_database_url(settings.database_url), pool_pre_ping=True)


@contextmanager
def session_scope(engine: Engine) -> Iterator[Session]:
    session = Session(bind=engine)
    try:
        yield session
        session.commit()
    except Exception:
        session.rollback()
        raise
    finally:
        session.close()
