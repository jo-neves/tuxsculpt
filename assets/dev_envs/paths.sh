# Written by tuxsculpt. Lets this user's shell find the programs in their home folder.
# The last folder wins.
for tuxsculpt_folder in go/bin .config/symfony-cli/bin .composer/vendor/bin \
    .config/composer/vendor/bin .opam/default/bin \
    .cabal/bin .ghcup/bin .dotnet/tools .dotnet .deno/bin .bun/bin \
    .opencode/bin .grok/bin \
    .sdkman/candidates/kotlin/current/bin .sdkman/candidates/gradle/current/bin \
    .sdkman/candidates/maven/current/bin .sdkman/candidates/java/current/bin \
    .cargo/bin .local/bin .local/share/mise/shims; do
    case ":$PATH:" in
    *":$HOME/$tuxsculpt_folder:"*) ;;
    *) [ ! -d "$HOME/$tuxsculpt_folder" ] || PATH="$HOME/$tuxsculpt_folder:$PATH" ;;
    esac
done
unset tuxsculpt_folder
export PATH
# Programs for .NET only find it with this. ~/.dotnet also exists for its settings alone, and mise
# loses its own copy when this names the wrong folder.
for tuxsculpt_folder in .local/share/mise/dotnet-root .dotnet; do
    [ ! -x "$HOME/$tuxsculpt_folder/dotnet" ] || export DOTNET_ROOT="$HOME/$tuxsculpt_folder"
done
unset tuxsculpt_folder
[ ! -d "$HOME/.sdkman/candidates/java/current" ] || export JAVA_HOME="$HOME/.sdkman/candidates/java/current"
