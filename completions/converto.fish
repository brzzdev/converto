complete -c converto -l cloud -d 'Leave cloud-only files alone, or download them' -r -f -a "download\t''
leave\t''"
complete -c converto -l images -d 'The format images become, apart from TIFFs and BMPs' -r -f -a "jxl\t''
jxl-lossless\t''
webp\t''"
complete -c converto -l misnamed -d 'Leave files with the wrong extension as they are, or rename those that aren\'t converted' -r -f -a "leave\t''
rename\t''"
complete -c converto -l mode -d 'How the run shares the computer with other work' -r -f -a "fast\t''
gentle\t''"
complete -c converto -l only -d 'Convert only images or only videos' -r -f -a "images\t''
videos\t''"
complete -c converto -l originals -d 'What happens to originals once their results are ready' -r -f -a "delete\t''
keep\t''
trash\t''"
complete -c converto -l tiffs-and-bmps -d 'The format TIFFs and BMPs become, which is jxl-lossless if it\'s left out' -r -f -a "jxl\t''
jxl-lossless\t''
webp\t''"
complete -c converto -l videos -d 'The format videos become' -r -f -a "av1\t''
h265\t''"
complete -c converto -l dry-run -d 'Show what a run would do, without changing anything'
complete -c converto -l no-subfolders -d 'Leave out files in subfolders'
complete -c converto -s h -l help -d 'Print help'
complete -c converto -s V -l version -d 'Print version'
