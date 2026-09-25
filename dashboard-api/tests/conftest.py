import os

os.environ.setdefault("DASHBOARD_API_BIND_HOST", "127.0.0.1")
os.environ.setdefault("DATABASE_URL", "postgresql://postgres:postgres@localhost:5432/spreadforge_test")
# FastAPI's TestClient sends `Host: testserver`; the app otherwise only
# accepts loopback Host headers (DNS-rebinding guard).
os.environ.setdefault("DASHBOARD_API_ALLOWED_HOSTS", "testserver")
