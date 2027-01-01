FROM python:3.13-slim-trixie AS build
COPY --from=ghcr.io/astral-sh/uv:0.13.7 /uv /usr/local/bin/
ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_DOWNLOADS=never \
    UV_PROJECT_ENVIRONMENT=/opt/telegram-mcp
WORKDIR /src
# The dependencies are their own layer, so a code change doesn't reinstall them.
COPY pyproject.toml uv.lock ./
RUN uv sync --locked --no-dev --extra proxy --no-install-project
COPY . .
RUN uv sync --locked --no-dev --extra proxy --no-editable
# resolve_helper downloads the pinned release for this architecture and checks
# its SHA-256. The daemon later finds the copy on PATH and downloads nothing.
RUN BOKU_HOME=/tmp/boku /opt/telegram-mcp/bin/python -c "import shutil; \
from telegram_mcp.session_store import State, resolve_helper; \
shutil.copy(resolve_helper(State.discover()), '/encrypt-secrets')" \
    && chmod 755 /encrypt-secrets

FROM python:3.13-slim-trixie
RUN useradd --uid 1000 --create-home telegram
COPY --from=build /encrypt-secrets /usr/local/bin/
COPY --from=build /opt/telegram-mcp /opt/telegram-mcp
COPY docker/serve.py /usr/local/bin/serve-container
ENV PATH=/opt/telegram-mcp/bin:$PATH PYTHONUNBUFFERED=1 BOKU_HOME=/home/telegram/.boku
# Messages tell the user to run this command, and clients leave starting the
# daemon to serve-container. The update notice names a command for the host.
ENV TELEGRAM_MCP_COMMAND="docker exec -it telegram-mcp telegram-mcp" \
    JIYUU_MCP_NO_UPDATE_CHECK=1
USER telegram
WORKDIR /home/telegram
# A new volume copies the owner and mode of the directory it covers, and the
# store accepts only a private directory of its own user.
RUN mkdir -p -m 700 .boku .boku/telegram-mcp .boku/telegram-mcp/secrets
CMD ["serve-container"]
