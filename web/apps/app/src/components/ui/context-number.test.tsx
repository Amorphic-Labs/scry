import { cleanup, render } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { ContextNumber } from "./context-number";

afterEach(cleanup);

test("the context sets its numbers apart from its words", () => {
  const { container } = render(
    <p>
      <ContextNumber>$10.46</ContextNumber> in the last hour, <ContextNumber>{412}</ContextNumber>{" "}
      calls
    </p>,
  );

  expect(container.textContent).toBe("$10.46 in the last hour, 412 calls");
  const numbers = [...container.querySelectorAll("span")].map((n) => n.textContent);
  expect(numbers).toEqual(["$10.46", "412"]);
});
