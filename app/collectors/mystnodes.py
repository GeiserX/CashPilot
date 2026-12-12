"""MystNodes (Mysterium Network) earnings collector.

The balance and lifetime come from each node's own TequilAPI, which the worker
next to the node reads (``collector.node_read`` in the catalog, issue #488).
The cloud API at my.mystnodes.com cannot give either: its ``earningsTotal`` is
a trailing 30-day sum, which rose and fell as days left the window, and its
per-node ``lifetimeEarnings`` comes back as 0. The cloud login is still made,
so a wrong email or password fails here, and it serves the per-node breakdown.
"""

from __future__ import annotations

import logging
from typing import Any

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

CLOUD_BASE = "https://my.mystnodes.com/api/v2"


class MystNodesCollector(BaseCollector):
    """Collect earnings from MystNodes cloud API."""

    platform = "mysterium"

    def __init__(
        self,
        email: str = "",
        password: str = "",
    ) -> None:
        super().__init__()
        self.email = email
        self.password = password
        self._access_token: str | None = None
        self._refresh_token: str | None = None
        #: What the workers read from each node, set by the caller before
        #: collect(): dicts with ``node``, ``balance`` and ``lifetime``.
        self.node_readings: list[dict[str, Any]] | None = None
        #: Set with node_readings: names of the workers that did not answer this
        #: time, node id -> the worker that last read it, every node id a worker
        #: has ever read, and whether some worker has not heartbeated since start.
        self.unreached_workers: list[str] = []
        self.node_readers: dict[str, str] = {}
        self.known_nodes: set[str] = set()
        self.workers_settling = False

    async def _authenticate(self, client: httpx.AsyncClient) -> str:
        """Obtain access token via cloud login."""
        resp = await client.post(
            f"{CLOUD_BASE}/auth/login",
            json={
                "email": self.email,
                "password": self.password,
                "remember": True,
            },
        )
        resp.raise_for_status()
        data = resp.json()
        self._access_token = data.get("accessToken", "")
        self._refresh_token = data.get("refreshToken", "")
        if not self._access_token:
            raise base.ShapeError("No accessToken in MystNodes login response")
        return self._access_token

    async def _refresh(self, client: httpx.AsyncClient) -> str:
        """Refresh access token."""
        if not self._refresh_token:
            return await self._authenticate(client)
        resp = await client.post(
            f"{CLOUD_BASE}/auth/refresh",
            json={"refreshToken": self._refresh_token},
        )
        if resp.status_code in (401, 403):
            return await self._authenticate(client)
        resp.raise_for_status()
        data = resp.json()
        self._access_token = data.get("accessToken", "")
        self._refresh_token = data.get("refreshToken", self._refresh_token)
        return self._access_token

    async def _ensure_token(self, client: httpx.AsyncClient) -> dict[str, str]:
        """Ensure we have a valid token and return auth headers."""
        if not self._access_token:
            await self._authenticate(client)
        return {"Authorization": f"Bearer {self._access_token}"}

    async def _get_with_retry(self, client: httpx.AsyncClient, url: str, params: dict | None = None) -> httpx.Response:
        """GET with automatic token refresh on 401."""
        headers = await self._ensure_token(client)
        resp = await client.get(url, headers=headers, params=params)
        if resp.status_code == 401:
            await self._refresh(client)
            headers = {"Authorization": f"Bearer {self._access_token}"}
            resp = await client.get(url, headers=headers, params=params)
        return resp

    async def collect(self) -> EarningsResult:
        """The nodes' unsettled MYST as the balance, with each node's figures."""
        if not self.email or not self.password:
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error="MystNodes email/password not configured",
            )
        try:
            client = self._get_client(timeout=30)
            await self._retry(lambda: self._authenticate(client))
        except Exception as exc:
            base.log_failure(logger, "MystNodes", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.classify_exception(exc),
            )
        account_nodes = await self._online_node_ids(client)
        # By node id: one node reported twice must not count twice.
        nodes = list({n["node"]: n for n in self.node_readings or [] if n.get("node") and not n.get("error")}.values())
        # Online nodes on the account that no worker read: CashPilot cannot see
        # what they hold, so the user is told the balance leaves them out.
        read_ids = {str(n["node"]).lower() for n in nodes}
        unread = sorted(i for i in account_nodes or [] if i not in read_ids)
        # A node a worker has read before was missed, not misplaced: its worker
        # did not answer (restarting, busy) or did not report it this time.
        unreached = list(dict.fromkeys(self.unreached_workers))
        missed = [self._missed(i, unreached) for i in unread if i in self.known_nodes]
        never = [i for i in unread if i not in self.known_nodes]
        if not nodes and missed and not never:
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=" ".join(missed) + " CashPilotClub tries again on the next collection.",
                error_kind=base.KIND_UNREAD,
            )
        if not nodes:
            # No fallback to the cloud figure: a 30-day sum stored as a balance
            # is the bug this replaced, and it looks like a real reading.
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=(
                    # A node read before keeps its explanation, so an unreachable
                    # worker is still named when another node was never read;
                    # with none to explain, the workers that did not answer are named.
                    "".join(f"{m} " for m in missed)
                    + (
                        f"CashPilotClub couldn't reach {'worker' if len(unreached) == 1 else 'workers'} "
                        f"{', '.join(unreached)}. "
                        if unreached and not missed
                        else ""
                    )
                    + "No CashPilotClub worker could read a Mysterium node's own balance"
                    + (f" ({', '.join(unread)})" if unread else "")
                    + ". CashPilotClub reads it inside the node, so the node has to run on a CashPilotClub worker "
                    "that is online and up to date. MystNodes' cloud total covers the last 30 days only, "
                    "so it is not used."
                ),
                # The login worked: the credentials are not what is wrong.
                error_kind=base.KIND_UNREAD,
            )
        if self.workers_settling:
            # Right after a start, a node never read may run on a worker that
            # has not heartbeated yet: say nothing until the next collection.
            never = []
        sentences = list(missed)
        if never:
            which = "1 online node" if len(never) == 1 else f"{len(never)} online nodes"
            sentences.append(
                f"{which} on your MystNodes account ran on no CashPilotClub worker this time, so the Mysterium "
                f"balance leaves out what they hold, or uses what they last reported: {', '.join(never)}. "
                "CashPilotClub can only read a node that runs on one of its workers."
            )
        warning = " ".join(sentences) or None
        return EarningsResult(
            platform=self.platform,
            balance=round(sum(float(n["balance"]) for n in nodes), 6),
            currency="MYST",
            warning=warning,
            nodes=[
                {
                    "node": n["node"],
                    "balance": float(n["balance"]),
                    "lifetime": float(n["lifetime"]),
                    **{k: n[k] for k in ("worker_id", "account_id") if k in n},
                    **{k: float(n[k]) for k in ("settled_net", "settled_fees") if n.get(k) is not None},
                }
                for n in nodes
            ],
        )

    def _missed(self, node: str, unreached: list[str]) -> str:
        """Why a node read before was not read now, in one sentence."""
        reader = self.node_readers.get(node)
        if unreached and (reader is None or reader in unreached):
            where = reader or ", ".join(unreached)
            worker = "worker" if reader or len(unreached) == 1 else "workers"
            return (
                f"CashPilotClub couldn't reach {worker} {where} to read node {node}; the balance uses its last reading."
            )
        last = f", last read on {reader}" if reader else ""
        return f"No worker reported node {node} this time{last}; the balance uses its last reading."

    async def _online_node_ids(self, client: httpx.AsyncClient) -> list[str] | None:
        """Lowercase ids of the account's online nodes, or None if the list could not be read.

        Only used to say which nodes no worker read, so a failure here never
        fails the collection.
        """
        try:
            resp = await self._get_with_retry(client, f"{CLOUD_BASE}/node", params={"page": 1, "itemsPerPage": 100})
            resp.raise_for_status()
            listed = resp.json().get("nodes")
            if not isinstance(listed, list):
                return None
            return [
                str(n["identity"]).lower()
                for n in listed
                if isinstance(n, dict) and n.get("identity") and (n.get("nodeStatus") or {}).get("online")
            ]
        except Exception as exc:  # noqa: BLE001 - the node list only words a warning
            logger.info("Could not list the MystNodes account's nodes: %s", exc)
            return None

    async def get_per_node_earnings(self) -> list[dict[str, Any]]:
        """Fetch per-node earnings from the MystNodes cloud API.

        Returns a list of dicts with:
          - identity: str (0x... address)
          - name: str (user-assigned node name or "unnamed")
          - local_ip: str
          - online: bool
          - earnings_myst: float (30-day MYST earnings)
          - lifetime_myst: float (lifetime total MYST)
          - lifetime_settled_myst: float
          - lifetime_unsettled_myst: float
        """
        if not self.email or not self.password:
            return []
        try:
            client = self._get_client(timeout=30)
            resp = await self._retry(
                lambda: self._get_with_retry(
                    client,
                    f"{CLOUD_BASE}/node",
                    params={"page": 1, "itemsPerPage": 100},
                )
            )
            resp.raise_for_status()
            data = resp.json()

            result = []
            for node in data.get("nodes", []):
                # Sum 30-day earnings across all service types
                earnings_30d = sum(float(e.get("etherAmount", 0)) for e in node.get("earnings", []))

                lifetime = node.get("lifetimeEarnings") or {}
                total_ether = float(lifetime.get("totalEther", 0))
                settled = float(lifetime.get("settledEther", 0))
                unsettled = float(lifetime.get("unsettledEther", 0))

                result.append(
                    {
                        "identity": node.get("identity", ""),
                        "name": node.get("name") or "",
                        "local_ip": node.get("localIp", ""),
                        "online": (node.get("nodeStatus", {}).get("online", False)),
                        "country": (node.get("country", {}).get("code", "")),
                        "version": node.get("version", ""),
                        "earnings_myst": round(earnings_30d, 6),
                        "lifetime_myst": round(total_ether, 6),
                        "lifetime_settled_myst": round(settled, 6),
                        "lifetime_unsettled_myst": round(unsettled, 6),
                    }
                )
            return result
        except Exception as exc:
            base.log_failure(logger, "MystNodes per-node", exc)
            return []
