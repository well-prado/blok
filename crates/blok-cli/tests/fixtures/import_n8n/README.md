# Workflows for `import_n8n_e2e`

Thirty-three workflows in n8n's export format, written for this test: none comes from n8n's
repository, from its template library or from anybody's account, and no code of n8n is here. The
names, texts, addresses and credentials in them are made up.

`expected/answers.json` holds what a real n8n (3.7.6, its public Docker image used as a black box)
answered to the same requests, and the calls it made to the same fake services: status, body, and
each call's method, address and body. Two things were taken out, because they do not change what a
person gets: Telegram's `disable_web_page_preview`, and `+` for a space in an address, written
`%20`.

The first eleven but `08` and `10`, `13` to `17`, `22`, `25`, `26` and `31` to `33`, need nothing from outside. `08` and `23` need Luxon, `10` and
`12` the Nodes of the catalog: set `BLOK_TEST_CATALOG` to a checkout of it to run all of them.

`17` starts with a form's page and waits for a person, so it has a test of its own: the steps after
the answer get what the real n8n gave them.

`18` is an agent with tools and a memory. Its answer comes after its run ends, so it has a test of its
own too, with the texts the real n8n answered to the same model. It needs the catalog.

`19` keeps texts by their meaning, finds them and answers from them. The test has two small models of its own in place of
the catalog's, so it needs nothing from outside; the texts and scores are the real n8n's, with the same model of vectors.

`20` is an MCP server with three tools, and `21` lets a model sort texts by subject and by feeling. Each has a test of its own, with what the real
n8n answered to the same calls; the model of `21` is a small one of the test's.

`22` turns a letter into Markdown, a feed of XML into a spreadsheet and back, and makes a file in a person's code; `23` counts days with both versions of
n8n's dates.

`24` starts with a message on WhatsApp or in a Slack channel. Its test sends what those two send; which messages start it, and what each step reads of
them, is what the real n8n did with the same calls.

`25` compares two price lists and tells each piece of news once, over its runs; `26` answers with a file.

`27` starts with an answered form of Typeform or a payment of Stripe, and `28` shows a photo to a model that answers with a list. Each has a test of its
own: what the calls become, and the items of the answer, are the real n8n's.

`29` is a form of two pages that ends with words of its own, and `30` gives another service the address that goes on with the run and waits for its
call. Each has a test of its own: the page's item, the call's and the answers are the real n8n's.

`31` counts words in Python, once for each item and once for all.

`32` reads every page of three services: by a number until a page is empty, by the address of the next page, and with a field of the body until a status.
`33` signs each order with the customer's secret and calls a workflow written inside it.

`34` puts every item in one batch and reads the first item of a step before the loop; `35` searches with JMESPath, by a library of npm.
