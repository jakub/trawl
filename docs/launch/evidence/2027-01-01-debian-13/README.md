# Debian 13 amd64 installation on 2027-01-01

A fresh Debian 13.7 amd64 VM passed the [installation checks](transcript.txt)
with the packages from [Linux distribution run 53210718672](https://github.com/jakub/trawl/actions/runs/53210718672).
Both the product and tooling inputs were [`6ee190d1d`](https://github.com/jakub/trawl/commit/6ee190d1d1831465f092241f2b7b2deba41c6369).
The version label was `v1.0.0`. The run created no tag.

## What was tested

1. Verify the SHA-256 of the `deb-x86_64-unknown-linux-gnu` archive
   (artifact 18430454380) against the Actions digest
   `sha256:dda49a6645c9181e7a44328c365b2c8231e7d4bb74d57f7c08a1b68952c50032`. Verify the three file hashes again inside the guest.
2. Confirm that none of the three packages is installed. Run
   `apt-get install -y ./trawl-runtime_*.deb ./trawl-cli_*.deb ./trawl-server_*.deb`
   with the downloaded files. Check both services are disabled and stopped.
   This checks local installation. The public APT repository is checked after publication.
3. Follow the [deployment guide](../../../src/content/docs/operate/deployment.md)
   with separate PostgreSQL databases and owners. Run `fleet-admin migrate`,
   supply both database URLs in `/etc/default/trawld` and start the packaged
   units with the default configuration.
4. Run `trawld --doctor` and `trawl-web --doctor` as the service users.
   Check `trawl doctor -p prod --web-url http://127.0.0.1:8090` with the
   generated certificate pinned in the client profile.
5. Send one event with an ingest key using the
   [HTTPS probe](../../../../scripts/release/host-debian-probe.py).
   Check the submitted message with a human reader key using
   `trawl -p prod query 'service=host-ci last=15m | head 10'`.
   Sign in to the loopback origin in headless Chromium with the same reader
   key and verify the message in the results of `service=host-ci | table message`.

The transcript contains the guest's check results. It omits service logs,
database URLs and credentials. These hashes identify the tested packages.
The tag workflow rebuilds the packages for publication.

```text
32f43f2e7465521ee133c3f18586c6cebc2460bc108bcb373fad4efd18093aed  trawl-cli_1.0.0-1_amd64.deb
e8151766c9675a7bf5f485f4ee87467167951e01b5ccfd4766ac29b412115c3a  trawl-runtime_1.0.0-1_amd64.deb
8d1c48e457657af8fc625ea532a9ec1caa06dda15046208c3f46ee86c30185b2  trawl-server_1.0.0-1_amd64.deb
```
