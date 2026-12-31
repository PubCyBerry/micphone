"""Unit tests for Tailscale JSON parsing."""

from micphone.tailscale import parse_tailscale_status_json


def test_parse_tailscale_status_json():
    sample = {
        "BackendState": "Running",
        "MagicDNSSuffix": "tail123.ts.net",
        "CertDomains": ["my-pc.tail123.ts.net"],
        "Self": {
            "HostName": "my-pc",
            "DNSName": "my-pc.tail123.ts.net.",
            "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::1"],
            "Online": True,
        },
        "Peer": {
            "nodekey:1": {
                "HostName": "galaxy-s25",
                "DNSName": "galaxy-s25.tail123.ts.net.",
                "TailscaleIPs": ["100.64.0.25"],
                "OS": "android",
                "Online": True,
                "Active": True,
            },
            "nodekey:2": {
                "HostName": "old-laptop",
                "DNSName": "old-laptop.tail123.ts.net.",
                "TailscaleIPs": ["100.64.0.30"],
                "OS": "linux",
                "Online": False,
                "Active": False,
            },
        },
    }

    status = parse_tailscale_status_json(sample)
    assert status.installed is True
    assert status.running is True
    assert status.hostname == "my-pc"
    assert status.dns_name == "my-pc.tail123.ts.net"
    assert status.ipv4 == "100.64.0.10"
    assert status.https_enabled is True
    assert len(status.peers) == 2
    assert status.peers[0].hostname == "galaxy-s25"
    assert status.peers[0].online is True
