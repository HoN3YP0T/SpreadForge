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


def make_engine(settings: Settings | None = None) -> Engine:
    settings = settings or Settings.from_env()
    return create_engine(settings.database_url, pool_pre_ping=True)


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
