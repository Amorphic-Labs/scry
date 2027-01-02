import { expect, test } from "vite-plus/test";
import { outsideLink } from "./outside-link";

test.each([
  ["https://docs.example/a?b=1", "https://docs.example/a?b=1", "docs.example"],
  [
    "https://git.example:8443/a/b/pull/2",
    "https://git.example:8443/a/b/pull/2",
    "git.example:8443",
  ],
  [
    "https://github.com@other.example/a/b/pull/2",
    "https://other.example/a/b/pull/2",
    "other.example",
  ],
  ["https://ada:hunter2@git.example/a", "https://git.example/a", "git.example"],
  ["http://localhost:3000/", "http://localhost:3000/", "localhost:3000"],
  ["http://app.localhost/", "http://app.localhost/", "app.localhost"],
  ["http://127.1:5173/", "http://127.0.0.1:5173/", "127.0.0.1:5173"],
  ["http://[::1]:80/", "http://[::1]/", "[::1]"],
])("%s opens at its real host", (address, href, host) => {
  expect(outsideLink(address)).toEqual({ href, host });
});

test.each([
  "http://docs.example/",
  "http://localhost.evil.example/",
  "http://127.0.0.1.evil.example/",
  "http://192.168.0.1/",
  "javascript:alert(1)",
  "data:text/html,x",
  "file:///etc/passwd",
  "ssh://git@github.com/a/b",
  "/settings",
  "",
])("%s opens nothing", (address) => {
  expect(outsideLink(address)).toBeNull();
});
