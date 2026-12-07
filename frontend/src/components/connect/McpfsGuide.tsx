"use client";

import Link from "next/link";
import { PRODUCT_NAME, PRODUCT_WORDMARK } from "@/lib/brand";
import { CommandBlock, GuideFrame, GuideStep, Kbd, Note } from "./Guide";

// The same commands as docs/agents.md ("Mount Cupel as files (mcpfs)").
const MOUNT_AT = `/mnt/${PRODUCT_WORDMARK}`;
/** The commit of mcpfs these steps were tried with. */
const MCPFS_COMMIT = "48b359f59f";

const BUILD = `git clone https://github.com/openai/mcpfs
cd mcpfs
git checkout ${MCPFS_COMMIT}
cargo build --locked --release -p mcpfs-fusefs`;

const mountCommand = (url: string) => `sudo install -d -o "$USER" ${MOUNT_AT}
read -rsp 'Token: ' MCPFS_BEARER_TOKEN; echo; export MCPFS_BEARER_TOKEN
target/release/mcpfs-fusefs mount '${url}?deadline_ms=4500&pages=2000' ${MOUNT_AT}`;

const USE = `${MOUNT_AT}/tools/recall --query 'What did we decide about pricing?' | jq
ls ${MOUNT_AT}/resources/cupel/vaults
cat ${MOUNT_AT}/resources/cupel/vaults/*/index.md
grep -ri 'pricing' ${MOUNT_AT}/resources`;

const UNMOUNT = `fusermount3 -u -- ${MOUNT_AT}
unset MCPFS_BEARER_TOKEN`;

/** mcpfs sends the token as it is, so only https (or an address on this computer) is safe. */
function safeForToken(url: string): boolean {
  if (!url) return true; // not known yet (first render): don't flash the warning
  const { protocol, hostname } = new URL(url);
  return protocol === "https:" || hostname === "localhost" || hostname === "[::1]" || hostname.startsWith("127.");
}

export default function McpfsGuide({ url }: { url: string }) {
  return (
    <GuideFrame
      id="mcpfs"
      intro={`mcpfs shows your ${PRODUCT_NAME} memory as files and commands on a Linux computer. It calls itself a developer demo, so treat it as one.`}
    >
      <ol className="flex flex-col" style={{ borderTop: "1px solid var(--border)" }}>
        <GuideStep n={1} title="Create a token that can only read">
          <p>
            Under Settings, API tokens, name it <Kbd>mcpfs</Kbd>, tick only Read memories, choose one memory space and give it an expiry.
          </p>
          <Link href="/settings?tab=tokens" className="btn btn-primary self-start">
            Open API tokens
          </Link>
        </GuideStep>
        <GuideStep n={2} title="Build mcpfs">
          <Note>It needs Linux, Rust, a C compiler, pkg-config, the OpenSSL development headers and FUSE 3.</Note>
          <CommandBlock value={BUILD} label="Build commands" />
        </GuideStep>
        <GuideStep n={3} title="Mount it">
          {safeForToken(url) ? (
            <>
              <Note>The second line asks for the token without showing it. The mount runs until you stop it, so keep that window open.</Note>
              <CommandBlock value={mountCommand(url)} label="Mount commands" />
            </>
          ) : (
            <p role="alert" className="soft-panel px-4 py-3 text-body leading-relaxed">
              This server&apos;s address is not <Kbd>https://</Kbd>, so mcpfs would send your token unprotected. Turn on HTTPS first, then open this page from the
              new address.
            </p>
          )}
        </GuideStep>
        <GuideStep n={4} title="Use it from a second window">
          <CommandBlock value={USE} label="Example commands" />
          <Note>
            If <Kbd>cat</Kbd> prints nothing for a page, as the one in newer Ubuntu releases does, read it with <Kbd>dd if=PAGE status=none</Kbd>.
          </Note>
        </GuideStep>
        <GuideStep n={5} title="Unmount when you finish">
          <CommandBlock value={UNMOUNT} label="Unmount commands" />
        </GuideStep>
        <GuideStep title="Limits to know">
          <ul className="list-disc pl-5 flex flex-col gap-1.5 text-body leading-relaxed">
            <li>The list of files is fixed when you mount. Mount again to see new pages.</li>
            <li>What a file says can be up to 30 seconds old.</li>
            <li>Anyone who can run the mounted tools acts with your token.</li>
            <li>After {PRODUCT_NAME} is upgraded, unmount and mount again. Until then every command fails.</li>
            <li>
              Searching many files with <Kbd>grep -r</Kbd> can reach the limit of requests per token (600 a minute unless the server sets another).
            </li>
            <li>
              Each space lists up to 2,000 pages here. Add <Kbd>--resource URI</Kbd> to the mount command for a page that is not listed.
            </li>
          </ul>
        </GuideStep>
      </ol>
    </GuideFrame>
  );
}
