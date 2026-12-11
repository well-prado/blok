<a id="readme-top"></a>

![GitHub Repo stars](https://img.shields.io/github/stars/deskree-inc/blok)
![GitHub forks](https://img.shields.io/github/forks/deskree-inc/blok)
![GitHub Issues or Pull Requests](https://img.shields.io/github/issues/deskree-inc/blok)
![GitHub License](https://img.shields.io/github/license/deskree-inc/blok)
![GitHub contributors](https://img.shields.io/github/contributors/deskree-inc/blok)
![Discord](https://img.shields.io/discord/1317176082268426240)


<!-- PROJECT LOGO -->
<br />
<div align="center">
  <a href="https://github.com/deskree-inc/blok">
    <img src="docs/assets/logo/dark.svg" alt="Logo" height="80">
  </a>

  <h3 align="center">Blok</h3>

  <p align="center">
    Blok  is an open-source framework that enables developers to build lightweight, modular, and scalable backend applications using Blok.
    <br />
    <a href="https://blok.build/"><strong>Explore the docs »</strong></a>
    <br />
    <br />
    <a href="https://github.com/deskree-inc/blok/issues/new?assignees=&labels=&projects=&template=bug_report.md&title=">Report Bug</a>
    ·
    <a href="https://github.com/deskree-inc/blok/issues/new?assignees=&labels=&projects=&template=feature_request.md&title=">Request Feature</a>
  </p>
</div>



<!-- TABLE OF CONTENTS -->
<details>
  <summary>Table of Contents</summary>
  <ol>
    <li>
      <a href="#about-the-project">About The Project</a>
    </li>
    <li>
      <a href="#getting-started">Getting Started</a>
    </li>
    <li><a href="#contributing">Contributing</a></li>
    <li><a href="#license">License</a></li>
    <li><a href="#contact">Contact</a></li>
  </ol>
</details>


## About The Project  

**Blok** is an open-source framework designed to simplify backend development by enabling developers to implement the **modular architecture** effortlessly. Built around a native **Rust** core, this framework helps you create lightweight, modular, and scalable backend systems that adhere to the **Single Responsibility Principle (SRP)**.  

By combining an intuitive API, programmatic workflow orchestration, and powerful tooling, blok allows you to focus on writing business logic while abstracting the complexities of infrastructure, scaling, and resource management.  

### Key Highlights  

- **Modular Architecture**: Divide backend logic into reusable, single-responsibility units that are easy to manage, scale, and debug.  
- **Developer-Friendly Tools**: Use the `blokctl` CLI for quick project setup, node and workflow scaffolding, and local development.  
- **Efficient and Scalable**: Built to support dynamic workflows with containerized execution and independent scalability for each blok.  
- **Community-Driven**: Collaborate, share, and benefit from a growing library of community-created nodes and workflows.  

### Why Blok?  

Modern backend development often suffers from over-engineered solutions, resource inefficiencies, and complex architectures. **Blok** addresses these pain points by offering:  

- **Modular Design**: Reuse components across projects, reducing redundancy and improving productivity.  
- **Simplified Scaling**: Focus on scaling individual bloks based on real-time demands, optimizing resource usage.  
- **Flexibility**: Build workflows programmatically or using pre-built templates for common tasks like HTTP APIs, event processing, and scheduled jobs.  

With **Blok**, backend development becomes modular, predictable, and future-proof, making it ideal for both small projects and large-scale systems.  


<p align="right">(<a href="#readme-top">back to top</a>)</p>


<!-- GETTING STARTED -->
## Getting Started

Install the native CLI (macOS and Linux, x64 and arm64; it checks the SHA-256), then create and run a project:

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
# Windows: download blokctl-x86_64-pc-windows-msvc.exe from the releases page.
# From source: cargo build --release -p blok-cli --bin blokctl

blokctl init my-app --runtimes runtime.nodejs,runtime.python3   # creates ./my-app (omit the name to use the current directory)
cd my-app
blokctl new node demo/hello@1 --runtime runtime.nodejs
blokctl new workflow hello --node demo/hello@1
blokctl check && blokctl doctor
blokctl dev --port 3000                             # HTTP + OpenAPI + MCP + Studio at /__blok

curl -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{}'
```

* **Node** is a small functioning unit designed to perform a specific task within a workflow
* **Workflow** is a collection of nodes group together in a certain sequence to create a piece of business logic that starts with a trigger
* **Trigger** is an event or condition that starts the execution of a workflow

Authoring rules and the full command reference live in [AGENTS.md](AGENTS.md).

<p align="right">(<a href="#readme-top">back to top</a>)</p>


<!-- CONTRIBUTING -->
## Contributing

Contributions are what make the open source community such an amazing place to learn, inspire, and create. Any contributions you make are **greatly appreciated**.

If you have a suggestion that would make this better, please fork the repo and create a pull request. You can also simply open an issue with the tag "enhancement".
Don't forget to give the project a star! Thanks again!

1. Fork the Project
2. Create your Feature Branch (`git checkout -b feature/AmazingFeature`)
3. Commit your Changes (`git commit -m 'Add some AmazingFeature'`)
4. Push to the Branch (`git push origin feature/AmazingFeature`)
5. Open a Pull Request

<!-- LICENSE -->
## License

Distributed under the Apache License 2.0. See `LICENSE.txt` for more information.

<p align="right">(<a href="#readme-top">back to top</a>)</p>



<!-- CONTACT -->
## Contact

Discord: [Blok](https://discord.gg/uFs9bYwfM9)

X: [@blok_ts](https://x.com/blok_build)

Reddit: [r/blok](https://www.reddit.com/r/blok/)

Project Link: [https://github.com/deskree-inc/blok](https://github.com/deskree-inc/blok)

<p align="right">(<a href="#readme-top">back to top</a>)</p>

<!-- ACKNOWLEDGMENTS -->
## Acknowledgments

Some awesome tools used in the project:

* [Grafana](https://github.com/grafana/grafana)
* [Docker](https://github.com/docker)
* [Open Telemetry](https://github.com/open-telemetry)

<p align="right">(<a href="#readme-top">back to top</a>)</p>
